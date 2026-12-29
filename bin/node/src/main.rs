#[macro_use]
extern crate node_home;

mod device;
#[cfg(unix)]
mod join;
mod json;
#[cfg(unix)]
mod lifetime;
mod lineage;
mod link;
mod mcp;
mod sealed;
#[cfg(unix)]
mod service;
mod told;
mod typed;
mod under_way;
#[cfg(unix)]
mod voted;
#[cfg(test)]
mod written;

use std::collections::BTreeMap;
use std::error::Error as _;
use std::ffi::OsString;
use std::io::{ErrorKind, Read as _};
use std::net::SocketAddr;
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use abi::carrier::{
    self,
    valset::{Grant, Invite},
};
use abi::protocol::{History, after_opening};
use abi::version::Version;
use abi::{BlobId, HashKind, Outcome, ProgramId, Receipt, role};
use borsh_json::discover::Ask;
use clap::{Args, Parser, Subcommand};
use commonware_runtime::Runner as _;
use commonware_runtime::tokio::Runner;
use futures::StreamExt as _;
use host::Layer;
use keyscheme::Signer;
use node::{Frame, Preconfirm, Signing as _, Steady};
use node_home::adopted::{self, Role, Stayed, moves};
use node_home::{End, Hold, Holder, out};
use node_seal::invite::Invite as Invited;
use noded::signalled;
use noded::wire::{Admin, HaloDoor, OnRouter, Status, Submitted, TxEnd};
use noded::{
    ArtifactSettings, Client, ConsensusSettings, CpuList, Endpoint, HaloConfig, Joining,
    KeepBlocks, LoadConfig, LoadSettings, Logs, NodeConfig, Pass, Place, Settings, Source, Upload,
    Workspace, runtime_config,
};
use program_client::computer::Speaker;
use runtime::heap::Heap;

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[global_allocator]
static ALLOCATOR: Heap<tikv_jemallocator::Jemalloc> = Heap(tikv_jemallocator::Jemalloc);

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[unsafe(export_name = "malloc_conf")]
static ONE_ARENA_A_CORE: &[u8; 16] = b"narenas_ratio:1\0";

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
#[global_allocator]
static ALLOCATOR: Heap<std::alloc::System> = Heap(std::alloc::System);

const CLIENT: &str = concat!("ducktape-cli/", env!("CARGO_PKG_VERSION"));

#[derive(Parser)]
#[command(
    name = "ducktape",
    about = "a node of a ducktape network, and the client that talks to it",
    long_about = concat!(
        "ducktape runs a node of a ducktape network: a shared chain where people and agents\n",
        "work together under one set of rules, the programs the network runs. The node keeps\n",
        "the network's state, takes part in its consensus and serves the app's API. The same\n",
        "binary is the client: from this terminal it asks a node's programs queries, sends them\n",
        "ops signed by your wallet key, and manages the node's keys and service."
    ),
    after_help = concat!(
        "To start:\n",
        "  ducktape run                          a new node, waiting to be set up: it prints the address\n",
        "                                        and code the app or ducktape-found founds a network with\n",
        "  ducktape run --join <url>             join a running network and run its node\n",
        "  ducktape service install              keep this workspace's node running\n",
        "  ducktape nodes                        every node on this computer, down ones too\n",
        "  ducktape start --renew                start one that is down, on the newest release\n",
        "  ducktape status                       see the node's height and identity\n",
        "  ducktape wallet new <name>            make the key that signs your queries and ops\n",
        "  ducktape schema                       every program the network runs and what it is for\n",
        "  ducktape schema <program>             what it can be asked and sent\n",
        "  ducktape schema <program> --op <name>  one op's shape, with an example to edit\n",
        "  ducktape query <program> <query>      ask a program, in JSON\n",
        "  ducktape op <program> <op> --land     send a program an op, in JSON, and see what it returned"
    ),
    version = node_home::build_version()
)]
struct Cli {
    #[arg(
        long,
        global = true,
        help = "the node's workspace [default: $DUCKTAPE_HOME]"
    )]
    workspace: Option<PathBuf>,
    #[arg(
        long,
        global = true,
        help = "the directory holding the node's identity.key [default: the workspace]"
    )]
    node_keys: Option<PathBuf>,
    #[arg(
        long,
        global = true,
        help = "the node to talk to [default: the workspace's node]"
    )]
    node: Option<String>,
    #[command(subcommand)]
    verb: Verb,
}

#[derive(Subcommand)]
enum Verb {
    #[command(about = "print the binary's version and node contract")]
    Version,
    #[command(about = "print this workspace's node key; --create mints it first")]
    Identity {
        #[arg(
            long,
            help = "mint the node key, refusing if the workspace already holds one"
        )]
        create: bool,
    },
    #[command(
        hide = true,
        about = "serve one session this node leads over stdin and stdout; the node starts it \
                 confined"
    )]
    Session,
    #[command(
        hide = true,
        about = "compile the code on stdin and keep what comes of it; the node starts it"
    )]
    Prepare {
        #[arg(help = "the folder the node keeps its compiled codes in")]
        images: PathBuf,
    },
    #[command(
        name = adopted::TAKES_OVER,
        hide = true,
        about = "say whether this core runs by the line it is given, and nothing else; the node that is \
                 to become it asks"
    )]
    TakesOver {
        #[arg(
            last = true,
            help = "what the node was started with, without its program"
        )]
        line: Vec<OsString>,
    },
    #[command(
        about = "found a network in this workspace from a founding file you wrote; `run` on an \
                 empty workspace founds one without it"
    )]
    Init {
        #[arg(
            help = "the founding file, beside the programs it names: programs' `make \
                    wasm-founding` packs one with only the network, time and validator to fill"
        )]
        founding: PathBuf,
        #[arg(
            long = "halo-address",
            value_parser = registered_halo,
            help = "host:port where members reach this node over halo (QUIC on UDP); it seats \
                    this node's validator entry in the founding file, or must match it"
        )]
        halo: String,
    },
    #[command(
        about = "enroll this workspace's key as a resident member that runs no node; nothing is \
                 synced"
    )]
    Enroll {
        source: String,
        #[arg(
            long = "halo-address",
            value_parser = registered_halo,
            help = "host:port where members reach this key over halo (QUIC on UDP)"
        )]
        halo: String,
        #[arg(
            long,
            help = "a validator's invite, in hex; none when the door is open"
        )]
        invite: Option<String>,
    },
    #[command(about = "run the node; a flag overrides the workspace's node.toml")]
    Run(Box<RunArgs>),
    #[command(
        subcommand,
        about = "a throwaway fork of a stopped network's state, run alone with no consensus: it takes any signer's ops with no proof, and makes blocks on its parent's block time or by hand"
    )]
    Fork(ForkVerb),
    #[command(
        about = "print the node's height, tip, root, epoch and identity, and what its router opened to it"
    )]
    Status,
    #[cfg(unix)]
    #[command(
        about = "print the cores the network votes on, the one it adopted last, how far its \
                 validators are with it, and where this workspace's node and halo are, as JSON"
    )]
    Core {
        #[command(subcommand)]
        verb: Option<voted::CoreVerb>,
    },
    #[command(
        about = "submit a signed frame to the pool; the payload is borsh bytes, from a file or \
                 stdin, as `encode --raw` writes them. With \
                 --preconfirm the node also runs it now and prints its predicted receipt; with \
                 --land it waits for the block that carries the frame and prints that block's \
                 height and receipt, or that the op goes on past that block and how `ended` is \
                 asked for its end, or `unlanded` when no block carried it before its anchor \
                 aged out; with both, it pools the one frame, prints its prediction and then \
                 waits for its block"
    )]
    Submit {
        program: String,
        payload: Option<PathBuf>,
        #[arg(long, help = PRECONFIRM)]
        preconfirm: bool,
        #[arg(long, help = LAND)]
        land: bool,
    },
    #[command(
        about = "print what the network's programs accept, as their own code tells it: with no \
                 program, every program that runs and what it is for; with one, its ops and \
                 queries; with --op or --query, that one's shape, what it returns and an example \
                 to edit and give `op` or `query`"
    )]
    Schema {
        #[arg(help = "a program, by the name `ducktape schema` lists it under")]
        program: Option<String>,
        #[command(flatten)]
        part: Part,
    },
    #[command(
        about = "send a program an op written as JSON, in the shape `schema <program> --op <name>` \
                 shows, signed by the active wallet key. Prints JSON: the pooled frame; with \
                 --preconfirm the predicted outcome and what the op returned; with --land the block \
                 that carried it and what the op returned, or `under_way` and the op's `id` where it \
                 goes on past that block, which `ended` takes; with both, that landed answer from \
                 the one frame pooled, its prediction under `preconfirmed`. A rejected or \
                 unlanded op fails"
    )]
    Op {
        program: String,
        #[arg(help = GIVEN_ASK)]
        op: String,
        #[arg(long, help = PRECONFIRM)]
        preconfirm: bool,
        #[arg(long, help = LAND)]
        land: bool,
    },
    #[command(
        about = "say how an op stands that goes on past its block, because it waits for another \
                 program or for a file's bytes. Prints JSON: `under_way` while it does, then the \
                 block it `ended` in and what it returned. An op that ended refused fails, with \
                 the reason"
    )]
    Ended {
        #[arg(help = "the op's id: `op` prints it under `pooled` and `id`")]
        id: String,
    },
    #[command(
        about = "print the bytes an op written as JSON is sent as, and send nothing: hex, which \
                 `decode` reads back, or with --raw the bytes themselves, for `vote role` and \
                 `submit`"
    )]
    Encode {
        program: String,
        #[arg(help = GIVEN_ASK)]
        op: String,
        #[arg(long, help = "write the bytes themselves to stdout in place of hex")]
        raw: bool,
    },
    #[command(
        about = "seal a value to a node, for one program there, and print it in hex, the way an op \
                 that takes a sealed value takes it: it leaves this computer locked, and only \
                 that program on that node opens it. The value is asked for unseen on a terminal, \
                 one line of any length, and else read from stdin byte for byte, as a key file of \
                 several lines is given. It is never an argument: a shell keeps those in its \
                 history and the process list shows them. It asks no node"
    )]
    Seal {
        #[arg(help = "the program that opens it, by the name `ducktape schema` lists it under")]
        program: String,
        #[arg(help = "the key of the node it opens it on, in hex, as that program names it")]
        node: String,
        #[arg(
            value_name = "FOR",
            help = "what in that program the value is for, written as the op's description says; \
                    left out for an op whose description names none"
        )]
        to: Option<String>,
    },
    #[command(
        about = "open a value sealed to the active wallet's `wallet recipient`, and write its \
                 bytes to stdout, or to a file with --to; on a terminal only with --show. It asks \
                 no node"
    )]
    Open(sealed::Opening),
    #[command(
        about = "print an op's bytes, given as hex, as the JSON its program's schema reads: the \
                 shape `op` takes, so bytes someone asks you to sign (an approval request's \
                 payload) are read before they are sent"
    )]
    Decode { program: String, hex: String },
    #[command(
        about = "ask a program a query written as JSON, in the shape `schema <program> --query \
                 <name>` shows, and print its reply as JSON; with --raw the query is borsh bytes from a file or stdin and the answer is its \
                 raw bytes on stdout"
    )]
    Query {
        program: String,
        #[arg(required_unless_present = "raw", conflicts_with = "raw", help = GIVEN_ASK)]
        query: Option<String>,
        #[arg(
            long,
            value_name = "FILE",
            num_args = 0..=1,
            help = "send borsh bytes from FILE, or stdin with none, and write the reply's bytes \
                    to stdout"
        )]
        raw: Option<Option<PathBuf>>,
        #[arg(
            long,
            help = "answer from the last confirmed block alone, leaving out what the node has run \
                    ahead of it"
        )]
        confirmed: bool,
    },
    #[command(
        about = "serve the Model Context Protocol on stdin and stdout, one JSON-RPC message a line, \
                 for any MCP client: network_schema, network_query and network_call over every \
                 program's live code, network_ended for a call that goes on past its block, and \
                 files_read and files_write, each op and query signed by \
                 the active wallet key, whose password comes from DUCKTAPE_PASSWORD; it refuses a \
                 key that acts as no agent account"
    )]
    Mcp,
    #[cfg(unix)]
    #[command(
        about = "bring this computer into the network of an invite as a full node, which keeps a \
                 copy of everything in it, and keep it running under the OS's service manager, or, \
                 where none answers, as `start` does; it \
                 is lent too, as a computer of the account the invite is for, at once or once that \
                 account says yes. Said again on a computer that keeps a copy, it starts the node \
                 afresh"
    )]
    Join {
        #[arg(
            long,
            value_name = "NODE@ADDRESS",
            value_delimiter = ',',
            help = "members of the network to join it through, comma-delimited: each its node's key \
                    in hex, @ and the wss:// address it registered. The line made for a computer \
                    names them, and the network's coordinators lead to the others"
        )]
        through: Vec<String>,
        #[arg(
            value_name = "INVITE",
            help = "the text of the invite made for this computer, in quotes"
        )]
        invite: String,
        #[arg(
            value_name = "NODE_INVITE",
            help = "the validator's invite that came with it, in hex, as `ducktape invite` prints one"
        )]
        node_invite: String,
    },
    #[cfg(unix)]
    #[command(
        subcommand,
        about = "this workspace's node kept running by the OS's service manager (launchd on \
                 macOS, systemd --user elsewhere), across terminals, app restarts and logins"
    )]
    Service(service::ServiceVerb),
    #[command(
        about = "print the network this workspace holds as JSON, whether or not its node runs: \
                 network and time (when it was founded, in ms), null where none is founded or \
                 joined yet"
    )]
    Founded,
    #[cfg(unix)]
    #[command(
        about = "start this workspace's node, unless one runs there: by the service manager where \
                 that keeps it, else in a session of its own, so it keeps running when the asker \
                 ends, and is started again if it goes away. It runs the workspace's own \
                 bin/ducktape, or this ducktape where there is none. Prints JSON: address, \
                 setup_code, workspace, pid, started (false when a node already runs there) and \
                 renewed"
    )]
    Start {
        #[arg(
            long,
            help = "first put the newest release's ducktape in the workspace's bin, checked against \
                    the release key's signature. One there that a signed file beside it names, of a \
                    release as new or newer, stays; any other is exchanged. A node that runs but \
                    does not serve is ended and started on it. One that serves is left as it is: \
                    its network's vote gives it another core"
        )]
        renew: bool,
    },
    #[cfg(unix)]
    #[command(
        about = "stop this workspace's node, if one runs there, wait for it to end and keep it \
                 stopped until it is started: here, in the app, or at the next login where the \
                 service manager keeps it. Prints how it ended as watch does"
    )]
    Stop,
    #[cfg(unix)]
    #[command(
        about = "wait until no process keeps this workspace, then print how its node ended as \
                 JSON: ended (asked, crashed or failed), said (why it failed) and log. With a pipe \
                 as its stdin it ends when that pipe closes, so it never outlives who asked"
    )]
    Watch,
    #[cfg(unix)]
    #[command(
        about = "print each node on this computer as a line of JSON, whether or not it runs: \
                 workspace, network and time (when it was founded, in ms), address, stands (runs, \
                 starts or down, with how it ended as watch says it), stopped (kept so until it is \
                 started), service, program (what its next start runs), node_keys and log; one that \
                 did not read says why under unread. They are the ducktape home's own, those the \
                 app keeps there and those the service manager keeps anywhere"
    )]
    Nodes,
    #[cfg(unix)]
    #[command(
        about = "take this workspace's node off this computer: stop it, take it from the service \
                 manager and delete what it wrote here, its key and its copy of the chain among \
                 them. It waits while an open epoch of the network it left still needs its votes, \
                 and refuses while the network counts on it: `ducktape leave` comes first. Prints \
                 JSON: workspace, and left, the files there that are no node's"
    )]
    Remove {
        #[arg(
            long,
            help = "go on though this node is its network's last validator, which ends the network \
                    for everyone"
        )]
        ends_network: bool,
        #[arg(
            long,
            conflicts_with = "ends_network",
            help = "go on whatever the network says, and where the node does not run to ask it. A \
                    network that counted on this node may stop"
        )]
        anyway: bool,
    },
    #[cfg(unix)]
    #[command(
        about = "put the newest release's commands in FOLDER, checked against the release key's \
                 signature: ducktape, ducktape-found, the others that release names for this \
                 computer, and git-remote-duck and git-duck, the names git runs ducktape by. A \
                 ducktape there that a signed file beside it names, of a release as new or newer, \
                 stays; any other is exchanged. Prints JSON: folder, commit, placed and newer_there"
    )]
    Get { folder: PathBuf },
    #[command(subcommand, about = "the content-addressed blobs the node holds")]
    Blob(BlobVerb),
    #[command(about = "follow a program's confirmed writes, one line per key")]
    Changes { program: String },
    #[command(about = "list every program and its code blob")]
    Programs,
    #[command(about = "print the node's log ring")]
    Logs,
    #[command(about = "retune the running node's log filter")]
    LogFilter { directives: String },
    #[command(about = "stop the running node")]
    Shutdown,
    #[command(about = "print the node's metrics")]
    Metrics,
    #[command(about = "print an invite this node signs: one stranger enrolls with it, once")]
    Invite {
        #[arg(long, default_value_t = 72)]
        hours: u64,
    },
    #[command(
        about = "print the link this network opens by from anywhere, a router between or not: a \
                 device a member uses goes straight in by it, and a new one asks another device of \
                 theirs. Where the network lists no coordinator to be found by, only the link with \
                 an invite leads a new device here, and only from the same Wi-Fi or private network"
    )]
    Link {
        #[arg(
            long,
            help = "put a new invite in the link, made by the active wallet's account: whoever \
                    holds it may make one account here, until that account is made or the invite \
                    is withdrawn"
        )]
        invite: bool,
    },
    #[command(
        about = "print the text an app from before networks opened by their link reaches this node \
                 with, with a new invite in it as `link --invite` makes one"
    )]
    Access,
    #[command(
        about = "print this network's card in hex, as `halo introduce` takes it: which computers run \
                 the network, signed by this one. An introducer's operator needs it once for a \
                 network whose first block names no computers; every other registers itself"
    )]
    Card,
    #[command(
        about = "print the line that adds a computer to this network, to paste at that computer's \
                 terminal, with an invite in it that the active wallet's account makes. A line a \
                 person makes for their own computer makes the first one it runs on theirs with \
                 nothing more to say, so it goes to that computer alone; any other brings in one \
                 that asks its owner. It stands until a computer uses it or it is withdrawn"
    )]
    InviteComputer {
        #[arg(
            long,
            value_name = "ACCOUNT",
            help = "whose computer it will be, by account number: a person's own if none is named, \
                    and an agent's person's"
        )]
        owner: Option<u64>,
    },
    #[command(
        about = "make the active wallet key an account of this network and print the account's \
                 number. A network that answers its own accounts alone takes a new one by \
                 invite: --access is the link `link --invite` printed there, or an app copied, \
                 whose invite this uses up"
    )]
    Account {
        name: String,
        #[arg(long, value_name = "LINK", value_parser = link::invite_in)]
        access: Option<Invited>,
    },
    #[command(
        subcommand,
        about = "put a device on an account you have, by a code of 8 letters that the device shows and \
                 any device of the account takes"
    )]
    Device(device::DeviceVerb),
    #[command(about = "take back an invite this node signed and nobody has enrolled with")]
    WithdrawInvite {
        #[arg(value_name = "HEX", value_parser = decode_invite, help = "the invite as `invite` printed it")]
        invite: Invite,
    },
    #[command(subcommand, about = "vote, as a validator, on a motion")]
    Vote(VoteVerb),
    #[command(
        about = "take this computer out of its network for good, by its own keys: its seat, its \
                 place on the halo list, its slots and what each program keeps of it. It joins again \
                 only under new keys. From any other computer its owner does the same with \
                 `ducktape op halo '{\"take_out\":{\"node\":\"<its key>\"}}'`, as the validators' vote \
                 does; a member that gives up its seat alone and goes on lending sends valset's leave"
    )]
    Leave,
    #[command(about = "register the host:port where members reach this node over halo")]
    Halo {
        #[arg(value_parser = registered_halo)]
        halo: String,
    },
    #[command(
        about = "say this node has no direct halo address: members reach it relayed or punched \
                 through and it dials no halo of its own, until `halo` registers one again"
    )]
    ClearHalo,
    #[command(subcommand, about = "the user keys that sign frames")]
    Wallet(WalletVerb),
    #[command(
        about = "sign a request for a service off the chain: the payload (a file or stdin) in a \
                 frame body for target, anchored at the tip with a fresh salt and signed by the \
                 active wallet key under namespace, which may not be one the node reads frames in, so \
                 the node never reads it as an op or a query; the frame's borsh bytes go to stdout"
    )]
    Sign {
        namespace: String,
        target: String,
        payload: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum ForkVerb {
    #[command(
        about = "make this workspace a fork of the stopped workspace --from: its state and blobs under a network id of its own; then `ducktape run` drives it"
    )]
    New {
        #[arg(long, help = "the stopped workspace the fork starts from")]
        from: PathBuf,
    },
    #[command(
        about = "on a fork, send a program an op as the signer key names, with no proof, and print what `op` prints; a validators vote is one of these per validator key"
    )]
    As {
        #[arg(help = "the signer's public key, in hex")]
        signer: String,
        program: String,
        #[arg(help = GIVEN_ASK)]
        op: String,
        #[arg(long, conflicts_with = "land", help = PRECONFIRM)]
        preconfirm: bool,
        #[arg(long, help = LAND)]
        land: bool,
    },
    #[command(about = "on a fork, make blocks back to back until its tip reaches the height")]
    Advance { height: u64 },
}

const GIVEN_ASK: &str = "the JSON itself, or - for stdin, where one past a shell's bound fits";
const PRECONFIRM: &str = "have the node run it now, ahead of its block, and print what it predicts";
const LAND: &str = "wait for the block that carries it and print what it did there";

#[derive(Args, Default)]
#[group(multiple = false, requires = "program")]
struct Part {
    #[arg(
        long,
        value_name = "NAME",
        help = "one op: its shape, what it returns and an example"
    )]
    op: Option<String>,
    #[arg(
        long,
        value_name = "NAME",
        help = "one query: its shape, its reply's and an example"
    )]
    query: Option<String>,
    #[arg(long, help = "every shape of the program at once")]
    whole: bool,
    #[arg(long, help = "the headings of the guide the program's code carries")]
    guide: bool,
    #[arg(
        long,
        help = "the section of its guide under this heading, as --guide lists it"
    )]
    heading: Option<String>,
}

#[derive(Args, Default)]
struct JoinArgs {
    #[arg(
        long = "join",
        value_name = "SOURCE",
        help = "a running node by its URL, or its network by the link `ducktape link --invite` \
                or an app shows, which reaches one behind a router: a workspace that joined no network \
                enrolls this node there and syncs its state from it, then runs; a joined \
                workspace runs as it is"
    )]
    source: Option<String>,
    #[arg(
        long,
        requires = "source",
        help = "with --join, where peers dial this node: tcp://host:port, tls://host:port, \
                ws://host[:port] or wss://host[:port]; without it the node dials the others \
                and is never dialed"
    )]
    address: Option<Endpoint>,
    #[arg(
        long = "halo-address",
        value_parser = registered_halo,
        requires = "source",
        help = "with --join, the host:port where members reach this node over halo (QUIC on \
                UDP); without it, --halo's socket when its host is one members can dial, else \
                none, and the network's coordinators introduce this node to the others. A \
                network on older programs may take in no node without one"
    )]
    halo_address: Option<String>,
    #[arg(
        long,
        requires = "source",
        help = "with --join, a validator's invite, in hex; none when the door is open"
    )]
    invite: Option<String>,
}

#[derive(Args)]
struct RunArgs {
    #[command(flatten)]
    join: JoinArgs,
    #[arg(
        long,
        help = "on a workspace that founded and joined no network, the programs folder setup \
                founds from (its agent-ready.toml, else founding.toml); left out, `programs` \
                beside this binary, else the programs archive this build names, downloaded"
    )]
    programs: Option<PathBuf>,
    #[arg(
        long,
        help = "the web app this node serves under /app, a folder; left out, `web` beside this binary, \
                else the one the network's validators voted for, or while a network names none, \
                the one in the release channel's programs pack"
    )]
    web: Option<PathBuf>,
    #[arg(
        long,
        help = setting(
            "the origin the artifact loader answers on, such as https://artifact.example.org: a request \
             naming its host gets the loader alone",
            "artifact.origin"
        )
    )]
    artifact_origin: Option<String>,
    #[arg(
        long = "artifact-page",
        help = setting(
            "a page origin the artifact loader takes messages from, such as https://example.org; give \
             one for each page",
            "artifact.pages"
        )
    )]
    artifact_pages: Vec<String>,
    #[arg(long, help = setting("the socket peers reach over tcp", "listen"))]
    listen: Option<SocketAddr>,
    #[arg(
        long,
        help = defaulted(
            "the socket the HTTP API and ws/wss peers reach",
            "http",
            noded::DEFAULT_HTTP
        )
    )]
    http: Option<SocketAddr>,
    #[arg(long, help = setting("the socket peers reach over tls", "tls"))]
    tls: Option<SocketAddr>,
    #[arg(
        long,
        help = setting(
            "the UDP socket desktop clients reach live tracks on over QUIC; without it they take \
             the websocket on the http port",
            "live"
        )
    )]
    live: Option<SocketAddr>,
    #[arg(
        long,
        help = setting(
            "the UDP socket halo binds; members dial the --halo-address this node registered",
            "halo"
        )
    )]
    halo: Option<SocketAddr>,
    #[arg(long, help = defaulted("the log filter", "log", noded::DEFAULT_LOG))]
    log: Option<String>,
    #[arg(
        long,
        value_parser = CpuList::parse,
        help = setting(
            "the CPUs, such as 0-5, that the threads ordering, applying and storing blocks run on; \
             the rpc runtime takes the CPUs of other cores. Unset, both run on every CPU",
            "block_cpus"
        )
    )]
    block_cpus: Option<CpuList>,
    #[arg(
        long,
        help = setting(
            "the bytes per second this node sends to other members over halo; unlimited when \
             absent",
            "load.halo_egress"
        )
    )]
    halo_egress: Option<u64>,
    #[arg(
        long,
        value_parser = permits,
        help = defaulted(
            "the streams members open to this node that wait for it to take them; past it the \
             node takes no more until one is taken",
            "load.halo_inbound_streams",
            HaloConfig::default().inbound_streams
        )
    )]
    halo_inbound_streams: Option<NonZeroUsize>,
    #[arg(
        long,
        value_parser = permits,
        help = defaulted(
            "the datagrams from members that wait for this node to read them; past it a datagram \
             is dropped",
            "load.halo_datagrams",
            HaloConfig::default().datagrams
        )
    )]
    halo_datagrams: Option<NonZeroUsize>,
    #[arg(
        long,
        value_parser = permits,
        help = defaulted(
            "the blobs this node sends to members at once",
            "load.blob_serves_in_flight",
            LoadConfig::default().blob_serves_in_flight
        )
    )]
    blob_serves_in_flight: Option<NonZeroUsize>,
    #[arg(
        long,
        value_parser = permits,
        help = defaulted(
            "the members' blob requests that wait for a send; past it a request is refused",
            "load.blob_backlog",
            LoadConfig::default().blob_backlog
        )
    )]
    blob_backlog: Option<NonZeroUsize>,
    #[arg(
        long,
        help = defaulted(
            "the blobs this node gathers from members at once",
            "load.blob_gatherers",
            LoadConfig::default().blob_gatherers
        )
    )]
    blob_gatherers: Option<NonZeroUsize>,
    #[arg(
        long,
        value_parser = permits,
        help = defaulted(
            "the live messages waiting for one session's loop; a full queue holds the publisher \
             back through the transport",
            "load.live_session_inbound",
            LoadConfig::default().live_session_inbound
        )
    )]
    live_session_inbound: Option<NonZeroUsize>,
    #[arg(
        long,
        value_parser = permits,
        help = defaulted(
            "the live messages and objects waiting for one session's connection; a session this \
             far behind is closed",
            "load.live_session_outbound",
            LoadConfig::default().live_session_outbound
        )
    )]
    live_session_outbound: Option<NonZeroUsize>,
    #[arg(
        long,
        value_parser = permits,
        help = defaulted(
            "the objects waiting for one live group stream's writer, to a client or a peer; past \
             it the group is dropped short",
            "load.live_group_queue",
            LoadConfig::default().live_group_queue
        )
    )]
    live_group_queue: Option<NonZeroUsize>,
    #[arg(
        long,
        value_parser = permits,
        help = defaulted(
            "the live lane items waiting for one peer's writer; past it the writer is dropped and \
             the peer resynced",
            "load.live_peer_queue",
            LoadConfig::default().live_peer_queue
        )
    )]
    live_peer_queue: Option<NonZeroUsize>,
    #[arg(
        long = "live-lane-backlog",
        hide = true,
        help = setting(
            "taken because an earlier release did, and read by nothing",
            "load.live_lane_backlog"
        )
    )]
    _live_lane_backlog: Option<String>,
    #[arg(
        long,
        value_parser = permits,
        help = defaulted(
            "the live lane datagrams waiting per peer; past it the oldest is dropped",
            "load.live_lane_per_sender",
            LoadConfig::default().live_lane_per_sender
        )
    )]
    live_lane_per_sender: Option<NonZeroUsize>,
    #[arg(
        long,
        help = defaulted(
            "how long a closed live session's last message gets to reach the client, in \
             milliseconds",
            "load.live_linger_ms",
            LoadConfig::default().live_linger.as_millis()
        )
    )]
    live_linger_ms: Option<NonZeroU64>,
    #[arg(
        long = "state-lane-backlog",
        hide = true,
        help = setting(
            "taken because an earlier release did, and read by nothing",
            "load.state_lane_backlog"
        )
    )]
    _state_lane_backlog: Option<String>,
    #[arg(
        long = "halo-lane-backlog",
        hide = true,
        help = setting(
            "taken because an earlier release did, and read by nothing",
            "load.halo_lane_backlog"
        )
    )]
    _halo_lane_backlog: Option<String>,
    #[arg(
        long,
        value_parser = permits,
        help = defaulted(
            "the asks of one account, one member or all strangers together this node works on at \
             once; the rest of theirs wait in their own line, and what waits is held to the room \
             this many of the largest asks take. The git objects this node lacks, its blobs of a \
             SHA-1 id, come in as many streams",
            "load.asks_at_once",
            "as many as the CPUs asks run on"
        )
    )]
    asks_at_once: Option<NonZeroUsize>,
    #[arg(
        long,
        help = defaulted(
            "the fuel one query this node answers off the chain may burn, the queries it makes \
             included; past it the query is refused as out of fuel. Frames never take it",
            "load.query_fuel",
            "what the network lets one frame burn, or no cap on a network without limits; a \
             standing query is capped there too, at what a new network lets one frame burn"
        )
    )]
    query_fuel: Option<NonZeroU64>,
    #[arg(
        long,
        help = defaulted(
            "how many epoch closes back a row a program deleted still proves at the newest \
             close (/v1/prove): each close keeps the state log from the floor that many closes \
             back",
            "load.proven_closes",
            LoadConfig::default().proven_closes
        )
    )]
    proven_closes: Option<NonZeroUsize>,
    #[arg(
        long,
        value_name = "DAYS",
        help = defaulted(
            "for how many days this node keeps the network's blocks, or `all`; those before go for \
             good, a stretch of 65536 at a time, and none in the first 30 days",
            "load.keep_blocks_days",
            "7, and fewer where the disk is short of room"
        )
    )]
    keep_blocks_days: Option<KeepBlocks>,
    #[arg(
        long,
        help = defaulted(
            "how long a view waits for its leader's proposal, past the block time a leader may rest",
            "consensus.leader_timeout_ms",
            "1 block time"
        )
    )]
    leader_timeout_ms: Option<u64>,
    #[arg(
        long,
        help = defaulted(
            "how long a view waits to certify a proposal, past the block time a leader may rest",
            "consensus.certification_timeout_ms",
            "30 block times"
        )
    )]
    certification_timeout_ms: Option<u64>,
    #[arg(
        long,
        help = defaulted(
            "how often a timed-out view resends its timeout vote",
            "consensus.timeout_retry_ms",
            "2 block times"
        )
    )]
    timeout_retry_ms: Option<u64>,
    #[arg(
        long,
        help = defaulted(
            "the account this node's halo asks to own it, the first time it joins",
            "halo_owner",
            "the founder, on the node that founds the network"
        )
    )]
    owner: Option<u64>,
}

impl RunArgs {
    fn settings(self) -> Settings {
        Settings {
            listen: self.listen.map(Place::Only),
            http: self.http.map(Place::Only),
            tls: self.tls,
            halo: self.halo.map(Place::Only),
            picked: Vec::new(),
            own_halo: None,
            router_port: None,
            follow_core: None,
            halo_owner: self.owner,
            live: self.live,
            log: self.log,
            block_cpus: self.block_cpus,
            load: LoadSettings {
                halo_egress: self.halo_egress,
                halo_inbound_streams: self.halo_inbound_streams,
                halo_datagrams: self.halo_datagrams,
                blob_serves_in_flight: self.blob_serves_in_flight,
                blob_backlog: self.blob_backlog,
                blob_gatherers: self.blob_gatherers,
                live_session_inbound: self.live_session_inbound,
                live_session_outbound: self.live_session_outbound,
                live_group_queue: self.live_group_queue,
                live_peer_queue: self.live_peer_queue,
                live_lane_per_sender: self.live_lane_per_sender,
                live_linger_ms: self.live_linger_ms,
                asks_at_once: self.asks_at_once,
                query_fuel: self.query_fuel,
                proven_closes: self.proven_closes,
                keep_blocks_days: self.keep_blocks_days,
            },
            consensus: ConsensusSettings {
                leader_timeout_ms: self.leader_timeout_ms,
                certification_timeout_ms: self.certification_timeout_ms,
                timeout_retry_ms: self.timeout_retry_ms,
            },
            light: None,
            artifact: ArtifactSettings {
                origin: self.artifact_origin,
                pages: self.artifact_pages,
            },
            unread: Vec::new(),
        }
    }
}

fn setting(what: &str, key: &str) -> String {
    format!("{what} [node.toml: {key}]")
}

fn defaulted(what: &str, key: &str, default: impl std::fmt::Display) -> String {
    format!("{what} [node.toml: {key}] [default: {default}]")
}

#[derive(Subcommand)]
enum BlobVerb {
    #[command(about = "fetch a blob's framed bytes to stdout")]
    Get { id: String },
    #[command(
        about = "put files on the network as one bundle of blobs, signed by the active wallet \
                 key's account; prints each blob's id"
    )]
    Put {
        #[arg(required = true)]
        files: Vec<PathBuf>,
        #[arg(long, help = "the kind of every blob in the bundle")]
        kind: String,
        #[arg(long, help = "wait until a quorum of validators hold the bundle")]
        wait: bool,
    },
    #[command(
        about = "read a file object (the id files stat names as node.file) into a local file: its \
                 chunks come over several streams, each checked against its id"
    )]
    Read {
        id: String,
        to: PathBuf,
        #[arg(
            long,
            help = "how many streams read its chunks [default: this machine's CPU count]"
        )]
        streams: Option<NonZeroUsize>,
    },
    #[command(about = "list the blob ids the state names and the node lacks")]
    Missing,
}

#[derive(Subcommand)]
enum VoteVerb {
    #[command(about = "seat a resident as a validator, once its node says that it caught up")]
    Promote { key: String },
    #[command(about = "unseat a validator; it stays a resident")]
    Demote { key: String },
    #[command(
        about = "take a member's seat; its halo stays listed and goes on lending, and the halo \
                 program's take_out, by its owner's `op halo` or by `vote role halo`, takes the whole \
                 computer out"
    )]
    Remove { key: String },
    #[command(about = "let anyone enroll without an invite")]
    Open,
    #[command(about = "make enrolling take an invite")]
    Close,
    #[command(
        about = "send the program bound to a role an op, its bytes in a file or on stdin as `ducktape encode --raw` writes them: `programs` schedules or cancels a program change, `halo` places a program on a node (`place_on`) or opens, sets or closes a lane"
    )]
    Role {
        role: String,
        op: Option<PathBuf>,
        #[arg(long, help = ROLLBACK)]
        rollback: bool,
    },
    #[command(
        about = "answer anyone, whether they sign (signed) or not (open), or this network's own accounts and computers alone (closed)"
    )]
    Queries { policy: Queries },
    #[command(
        subcommand,
        about = "send the programs role an op built from flags, so no vote is hand-made bytes"
    )]
    Programs(ProgramsVote),
    #[command(
        subcommand,
        about = "decide the protocol schedule: an existing ledger's history once, then each next version"
    )]
    Protocol(ProtocolVote),
    #[command(about = "vote for any motion the live valset declares, as JSON: \
                 {\"web\": {\"archive\": {\"sha256\": \"<id>\"}}}")]
    Motion {
        #[arg(help = GIVEN_JSON)]
        motion: Option<PathBuf>,
        #[arg(long, help = ROLLBACK)]
        rollback: bool,
    },
}

#[derive(Subcommand)]
enum ProtocolVote {
    #[command(
        about = "record the history a ledger ran before its validators decided its schedule. With \
                 no file it is composed from the node and printed, for every other validator to \
                 vote the same: the first version from the first block, which a network whose \
                 founding recorded no version ran"
    )]
    Import {
        #[arg(help = GIVEN_IMPORT)]
        history: Option<PathBuf>,
        #[arg(
            long,
            conflicts_with = "history",
            help = "the height by which every validator has voted [default: past the next two \
                    epoch openings]"
        )]
        requested: Option<u64>,
    },
    #[command(
        about = "adopt the next protocol version from a height, over the activation in force"
    )]
    Upgrade {
        #[arg(long)]
        previous_version: u64,
        #[arg(long)]
        previous_from: u64,
        #[arg(long)]
        next_version: u64,
        #[arg(long)]
        next_from: u64,
    },
}

impl ProtocolVote {
    fn begins_where_no_node_says_what_it_runs(&self) -> Option<u64> {
        match self {
            Self::Upgrade {
                previous_version,
                next_version,
                ..
            } if *previous_version < abi::version::Version::Running as u64 => Some(*next_version),
            _ => None,
        }
    }

    fn motion(self, status: &Status) -> Result<serde_json::Value, String> {
        Ok(match self {
            Self::Import { history, requested } => {
                let import = match history {
                    Some(history) => given_json(Some(history))?,
                    None => {
                        let import = composed(status, requested)?;
                        println!("{import}");
                        import
                    }
                };
                serde_json::json!({ "import_protocol": import })
            }
            Self::Upgrade {
                previous_version,
                previous_from,
                next_version,
                next_from,
            } => serde_json::json!({ "upgrade": {
                "previous": { "version": previous_version, "from": previous_from },
                "next": { "version": next_version, "from": next_from },
            } }),
        })
    }
}

const KEPT_FROM_BESIDE: &str = "macOS keeps the node from the other devices on its own network: allow it on the \
                                node's Mac, in System Settings, Privacy & Security, Local Network";

fn entrance(door: &HaloDoor) -> String {
    let port = door.port;
    let Some(router) = door.router.read() else {
        return format!(
            "udp {port}; the node is newer than this command and says of the router what it can't read"
        );
    };
    match router {
        OnRouter::Unasked => {
            format!("udp {port}; router_port = false, so the router is asked nothing")
        }
        OnRouter::Asking => format!("udp {port}; asking the router to open a port to it"),
        OnRouter::Unneeded => {
            format!("udp {port}; this computer has an address of its own outside")
        }
        OnRouter::Open { port: outside } => {
            format!("udp {port}, which the router opened at its port {outside}")
        }
        OnRouter::Behind => {
            format!("udp {port}; the router is itself behind another one, so it was left shut")
        }
        OnRouter::Refused { why } => format!("udp {port}; the router opened no port to it: {why}"),
    }
}

fn composed(status: &Status, requested: Option<u64>) -> Result<serde_json::Value, String> {
    let opening = |at| after_opening(at, status.epoch_length);
    let requested = requested.or_else(|| opening(opening(status.height)?));
    let history = History::FROM_THE_FIRST_BLOCK;
    Ok(serde_json::json!({
        "network": hex::encode(&status.network),
        "founding": {
            "genesis": hex::encode(status.genesis),
            "epoch_length": status.epoch_length,
            "version": Version::First as u64,
        },
        "history": {
            "layout": history.layout,
            "reads": history.reads,
            "measured_depth": history.measured_depth,
            "counted_depth": history.counted_depth,
            "renamed": history.renamed,
            "carrier": history.carrier,
            "kernel": history.kernel,
            "follows": history.follows,
            "calls_follow": history.calls_follow,
            "preparation_responder": null,
            "read_responder": null,
        },
        "requested": requested.ok_or("the node counts no epochs")?,
    }))
}

#[derive(Subcommand)]
enum ProgramsVote {
    #[command(
        about = "schedule a Set of a program to a code at a height, refused unless the code under \
                 its name is the expected one"
    )]
    ScheduleOver {
        #[command(flatten)]
        set: ScheduledSet,
        #[arg(
            long,
            help = "print the op's bytes as hex, encoded through the node's live programs schema, and send nothing"
        )]
        print: bool,
        #[arg(long, help = ROLLBACK)]
        rollback: bool,
    },
}

const GIVEN_JSON: &str = "the JSON itself, a file that holds it, or - for stdin [default: stdin]";

const GIVEN_IMPORT: &str = "valset's Import: the JSON itself, a file that holds it, or - for stdin";

const ROLLBACK: &str = "an explicit rollback: a programs Set may run code built from an ancestor \
                        of the source live under its name; without it the code must descend \
                        from that source";

impl VoteVerb {
    fn rollback(&self) -> bool {
        match self {
            VoteVerb::Role { rollback, .. } | VoteVerb::Motion { rollback, .. } => *rollback,
            VoteVerb::Programs(ProgramsVote::ScheduleOver { rollback, .. }) => *rollback,
            VoteVerb::Promote { .. }
            | VoteVerb::Demote { .. }
            | VoteVerb::Remove { .. }
            | VoteVerb::Open
            | VoteVerb::Close
            | VoteVerb::Queries { .. }
            | VoteVerb::Protocol(_) => false,
        }
    }
}

#[derive(Args)]
struct ScheduledSet {
    #[arg(long, help = "the program the Set lands, by its name")]
    program: String,
    #[arg(
        long,
        value_parser = blob_id,
        help = "the code it runs from the height on, sha256:<hex>, held as a blob of kind program"
    )]
    code: BlobId,
    #[arg(
        long,
        help = "the code under the name the Set replaces, sha256:<hex>, or none for a free name"
    )]
    expected: String,
    #[arg(long, help = "the height the Set lands at")]
    at: u64,
    #[arg(
        long,
        help = "the params it runs with from the height on, as hex, empty for none"
    )]
    params: String,
}

impl ScheduledSet {
    fn op(self) -> Result<serde_json::Value, String> {
        let expected = match self.expected.as_str() {
            "none" => serde_json::Value::Null,
            code => blob_json(&blob_id(code)?),
        };
        hex::decode(&self.params).sentence()?;
        Ok(serde_json::json!({"schedule_over": {
            "scheduled": {
                "height": self.at,
                "change": {"set": {
                    "program": self.program,
                    "code": blob_json(&self.code),
                    "params": self.params.to_ascii_lowercase(),
                }},
            },
            "expected": expected,
        }}))
    }
}

#[derive(Subcommand)]
enum WalletVerb {
    #[command(about = "mint a key; prints its public key and its mnemonic")]
    New {
        name: String,
        #[arg(
            long,
            default_value_t = keystore::Kind::MlDsa65,
            help = "ml_dsa65, or ed25519 for a network too old to check the other"
        )]
        scheme: keystore::Kind,
    },
    #[command(
        about = "restore a key from its mnemonic, asked for unseen on a terminal and else read \
                 from stdin, never an argument: a shell keeps those in its history and the \
                 process list shows them"
    )]
    Import {
        name: String,
        #[arg(
            long,
            help = "the scheme `wallet new` made the key under, ml_dsa65 or ed25519; every key \
                    made before the choice is ed25519. The words are the same for either and \
                    each gives another key"
        )]
        scheme: keystore::Kind,
    },
    #[command(about = "list the keys; the active one is starred")]
    List,
    #[command(about = "make a key the one that signs")]
    Use { name: String },
    #[command(
        about = "print the key others seal a value to for the active wallet, X25519 in hex, the \
                 same each time and brought back by the wallet's words; `open` opens what is \
                 sealed to it"
    )]
    Recipient,
    #[command(
        about = "sign with the active key, or with --node-key the node's own, a consent to a key \
                 joining an account, and print it as the JSON identity's add_key op takes as its \
                 consent"
    )]
    Consent {
        #[arg(long, help = "the account the key joins")]
        account: u64,
        #[arg(long, help = "the joining key in hex [default: the signing key]")]
        key: Option<String>,
        #[arg(
            long,
            help = "sign with the node's identity.key in place of the active wallet key"
        )]
        node_key: bool,
        #[arg(
            long,
            value_parser = key_scheme,
            help = "the joining key's scheme [default: the signing key's, or ed25519 for --key]"
        )]
        scheme: Option<keyscheme::KeyScheme>,
        #[arg(
            long,
            help = "the network it is for; refused unless the node runs it [default: the node's]"
        )]
        network: Option<String>,
        #[arg(long, help = EXPIRES)]
        expires: Option<u64>,
    },
}

const EXPIRES: &str = "the unix time in milliseconds past which identity refuses the consent; \
                       without it the consent never expires, which gives a leaked one to nobody: \
                       the add_key that uses it still needs the signature of the account's manager \
                       (or of the joining key, when a key already on the account consents), and \
                       the consent is bound to \
                       the joining key's generation, the account and the network";

fn key_scheme(name: &str) -> Result<keyscheme::KeyScheme, String> {
    serde_json::from_value(serde_json::Value::String(name.to_owned())).map_err(|e| e.to_string())
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum Queries {
    Signed,
    Open,
    Closed,
}

impl Queries {
    fn spoken(self) -> &'static str {
        match self {
            Queries::Signed => "signed",
            Queries::Open => "open",
            Queries::Closed => "closed",
        }
    }
}

fn main() -> std::process::ExitCode {
    if let Some(code) = halo_node::child_verb() {
        return code;
    }
    node_home::raise_open_file_limit();
    let cli = Cli::parse();
    exit(execute(cli))
}

fn exit(executed: Result<(), String>) -> ! {
    if let Err(error) = executed {
        eprintln!("ducktape: {error}");
        std::process::exit(1);
    }
    std::process::exit(0)
}

fn workspace_of(dir: Option<PathBuf>, node_keys: Option<PathBuf>) -> Result<Workspace, String> {
    let workspace = match dir {
        Some(dir) => Workspace::at(dir),
        None => Workspace::at(ducktape_home::root()?),
    };
    Ok(match node_keys {
        Some(keys) => workspace.node_keys_in(keys),
        None => workspace,
    })
}

fn takes_over(line: Vec<OsString>) -> Result<(), String> {
    let line = std::iter::once("ducktape".into()).chain(line);
    match Cli::try_parse_from(line).sentence()?.verb {
        Verb::Run(_) => Ok(()),
        _ => Err("this line runs no node".to_owned()),
    }
}

fn execute(cli: Cli) -> Result<(), String> {
    if let Verb::Version = cli.verb {
        println!(
            "ducktape {} contract {}",
            node_home::build_version(),
            noded::NODE_CONTRACT
        );
        return Ok(());
    }
    if let Verb::Session = cli.verb {
        return serve_session();
    }
    if let Verb::TakesOver { line } = cli.verb {
        return takes_over(line);
    }
    if let Verb::Prepare { images } = &cli.verb {
        return runtime::prepare::serve(std::io::stdin(), images).sentence();
    }
    node_home::service::reserves_what_it_hands_on_at().sentence()?;
    #[cfg(unix)]
    if let Verb::Nodes = cli.verb {
        return lifetime::nodes();
    }
    #[cfg(unix)]
    if let Verb::Get { folder } = &cli.verb {
        return lifetime::get(folder);
    }
    let workspace = workspace_of(cli.workspace, cli.node_keys)?;
    match cli.verb {
        Verb::Identity { create } => {
            let key = match create {
                true => workspace.create_identity(rand_core::UnwrapErr(rand::rngs::SysRng)),
                false => workspace.identity(),
            };
            let key = key.map_err(|error| match error {
                node_home::Error::NoKey(path) => format!(
                    "no node key at {}: `ducktape identity --create` mints one",
                    path.display()
                ),
                error => error.to_string(),
            })?;
            println!("{}", hex::encode(key.public_key()));
            Ok(())
        }
        Verb::Init { founding, halo } => {
            Runner::new(runtime_config(&workspace)).start(|context| async move {
                noded::init(Steady::new(context), &workspace, &founding, &halo)
                    .await
                    .sentence()
            })
        }
        Verb::Enroll {
            source,
            halo,
            invite,
        } => {
            let invite = invite.map(|hex| decode_invite(&hex)).transpose()?;
            let source = Source::read(&source).sentence()?;
            Runner::new(runtime_config(&workspace)).start(|context| async move {
                noded::enroll(Steady::new(context), &workspace, source, Some(halo), invite)
                    .await
                    .sentence()
            })
        }
        Verb::Run(args) => {
            #[cfg(unix)]
            if node_home::lifetime::is_keeper(&workspace)? {
                halo_node::delegated(&workspace, Role::Node)?;
                return node_home::lifetime::keep(&workspace);
            }
            adopted::become_at_start(&workspace, Role::Node, host::protocol::CURRENT)?;
            halo_node::delegated(&workspace, Role::Node)?;
            let handed = handed_sockets()?;
            let hold = match handed.hold {
                Some(hold) => workspace.handed_hold(hold),
                None => workspace.hold(Holder::Run),
            }
            .sentence()?;
            let ran = run(&workspace, *args, handed.http, &hold);
            ended(&workspace, &hold, ran)
        }
        #[cfg(unix)]
        Verb::Join {
            through,
            invite,
            node_invite,
        } => join::join(&workspace, &invite, &node_invite, through),
        #[cfg(unix)]
        Verb::Service(verb) => service::execute(&workspace, verb),
        #[cfg(unix)]
        Verb::Start { renew } => lifetime::start(&workspace, renew),
        #[cfg(unix)]
        Verb::Stop => lifetime::stop(&workspace),
        #[cfg(unix)]
        Verb::Watch => lifetime::watch(&workspace),
        #[cfg(unix)]
        Verb::Remove {
            ends_network,
            anyway,
        } => lifetime::remove(&workspace, ends_network, anyway),
        Verb::Founded => founded(&workspace),
        Verb::Fork(ForkVerb::New { from }) => {
            let log = workspace.settings().sentence()?.log;
            Logs::install(log.as_deref())?;
            let source = Workspace::at(from);
            let forked = noded::fork(&source, &workspace).sentence()?;
            println!(
                "forked {} at height {} as network {}; start it with `ducktape run`",
                source.dir().display(),
                forked.height,
                forked.network
            );
            Ok(())
        }
        Verb::Seal { program, node, to } => sealed::seal(&program, &node, to.as_deref()),
        Verb::Open(opening) => sealed::open(&workspace, opening),
        Verb::Wallet(verb) if !matches!(verb, WalletVerb::Consent { .. }) => {
            wallet(&workspace, verb)
        }
        verb => {
            let client = client(&workspace, cli.node)?;
            let reads = !matches!(verb, Verb::Status | Verb::Submit { .. });
            client_runtime()?.block_on(async {
                let client = match reads {
                    true => reading(&workspace, client).await?,
                    false => client,
                };
                talk(&workspace, &client, verb).await
            })
        }
    }
}

enum Stopped {
    Failed(String),
    Lost(String),
    Outdated(std::net::TcpListener),
    AskedAgain {
        at: u64,
        http: std::net::TcpListener,
    },
}

impl From<String> for Stopped {
    fn from(said: String) -> Stopped {
        Stopped::Failed(said)
    }
}

impl Stopped {
    fn of_node(error: noded::Error, http: std::net::TcpListener) -> Stopped {
        match error {
            noded::Error::HaloEnded(why) => Stopped::Lost(why),
            error @ noded::Error::Broke { again: true, .. } => Stopped::Lost(error.to_string()),
            noded::Error::Outdated { .. } => Stopped::Outdated(http),
            noded::Error::AskedAgain { at } => Stopped::AskedAgain { at, http },
            error => Stopped::Failed(said(&error)),
        }
    }
}

fn end_of(
    workspace: &Workspace,
    hold: &Hold,
    ran: Result<(), Stopped>,
) -> (End, Result<(), String>) {
    keeps_how_it_ended(workspace, &ran);
    let stayed = match ran {
        Ok(()) => return (End::Asked, Ok(())),
        Err(Stopped::Lost(said)) => return (End::Lost { said: said.clone() }, Err(said)),
        Err(Stopped::Failed(said)) => return (End::Failed { said: said.clone() }, Err(said)),
        Err(Stopped::Outdated(http)) => {
            adopted::become_in_place(workspace, Role::Node, &http, hold, node_home::was_asked)
        }
        Err(Stopped::AskedAgain { at, http }) => {
            adopted::start_again_in_place(at, &http, hold, node_home::was_asked)
        }
    };
    match stayed {
        Stayed::Asked => (End::Asked, Ok(())),
        Stayed::Failed(said) => (End::Failed { said: said.clone() }, Err(said)),
    }
}

fn keeps_how_it_ended(workspace: &Workspace, ran: &Result<(), Stopped>) {
    let dir = workspace.dir();
    let kept = match ran {
        Ok(()) | Err(Stopped::AskedAgain { .. }) => moves::stops(dir, Role::Node),
        Err(Stopped::Lost(said) | Stopped::Failed(said)) => moves::fails(dir, Role::Node, said),
        Err(Stopped::Outdated(_)) => Ok(()),
    };
    if let Err(error) = kept {
        tracing::error!(
            target: "ducktape::node",
            event = "core_unmarked",
            %error,
            "the workspace does not keep how this core ended"
        );
    }
}

fn ended(workspace: &Workspace, hold: &Hold, ran: Result<(), Stopped>) -> Result<(), String> {
    let (end, ran) = end_of(workspace, hold, ran);
    let recorded = hold.ended(end).sentence();
    let Err(said) = ran else {
        return recorded;
    };
    if let Err(unrecorded) = recorded {
        tracing::error!(
            target: "ducktape::node",
            event = "end_unrecorded",
            error = %unrecorded,
            "the workspace's record does not say how the node ended"
        );
    }
    Err(said)
}

fn run(
    workspace: &Workspace,
    mut args: RunArgs,
    handed_http: Option<std::net::TcpListener>,
    hold: &Hold,
) -> Result<(), Stopped> {
    let join = std::mem::take(&mut args.join);
    let programs = args.programs.take();
    let page = own_page(args.web.take())?;
    let mut flags = args.settings();
    flags.http = flags.http.or(kept_http(workspace).map(Place::Only));
    let joining = join.source.clone().filter(|_| !workspace.joined());
    if let Some(source) = joining {
        let ink = Ink::of_stdout();
        println!("\n  {}\n", ink.bold("ducktape · joining a network"));
        let told = |stage| print!("{}", joining_here(&ink, &stage, workspace.dir()));
        let sources = leading_back(vec![Source::read(&source).sentence()?])?;
        let stopped = joined_first(workspace, sources, join, &flags, told)?;
        if stopped {
            return Ok(());
        }
    }
    let pairing = noded::Pairing::settled(workspace, &flags).sentence()?;
    let mut set_up_http = handed_http;
    let waiting = workspace.waiting_setup_code().sentence()?;
    if let Some(code) = waiting {
        let set_up = set_up_first(
            workspace,
            code,
            programs,
            page.as_deref(),
            pairing.clone(),
            &flags,
            set_up_http,
            hold,
        );
        let http = match set_up? {
            SetUpEnded::Stopped => return Ok(()),
            SetUpEnded::Founded(http) => http,
        };
        set_up_http = Some(http);
    }
    let mut config = NodeConfig::load(workspace, flags).sentence()?;
    if let Some(block) = &config.block_cpus {
        config.load.rpc_cpus = Some(noded::pin_block_threads(block).sentence()?);
    }
    config.load.prepares = Some(adopted::own_program().sentence()?);
    let runtime = runtime_config(workspace).with_read_write_timeout(noded::LINK_TIMEOUT);
    Runner::new(runtime).start(|context| async move {
        let logs = Logs::install(config.log.as_deref())?;
        let mut signalled = Box::pin(signalled().sentence()?);
        let web = noded::Web::start(workspace, page.as_deref(), pairing);
        for setting in &config.unread {
            tracing::warn!(target: "ducktape::node", event = "setting_unread", setting, "node.toml names a setting this build does not have");
        }
        let listeners = config.listen.bind_over(set_up_http).sentence()?;
        let http = listeners.http.try_clone().sentence()?;
        let starting = noded::run_on(
            Steady::new(context),
            workspace,
            hold,
            logs,
            web,
            listeners,
            config.halo,
            config.load,
            config.timeouts,
        );
        let running = tokio::select! {
            running = starting => match running {
                Ok(running) => running,
                Err(error) => return Err(Stopped::of_node(error, http)),
            },
            () = &mut signalled => {
                stopped_starting();
                return Ok(());
            }
        };
        println!("http {}", running.http);
        let first = running.first_halo.clone();
        let base = halo_node::reachable_base(running.http);
        let stop = running.stopped(signalled);
        tokio::pin!(stop);
        if let Some(halo) = first {
            let publish = async {
                let local = client(workspace, Some(base))?;
                register_halo(workspace, &local, halo).await
            };
            tokio::select! {
                stopped = &mut stop => {
                    let ran = stopped.map_err(|error| Stopped::of_node(error, http));
                    exit(ended(workspace, hold, ran))
                }
                result = publish => {
                    if let Err(why) = result {
                        tracing::warn!(target: "ducktape::halo", event = "halo_unpublished", %why, "the first direct halo address was not registered");
                    }
                }
            }
        }
        let ran = stop.await.map_err(|error| Stopped::of_node(error, http));
        exit(ended(workspace, hold, ran))
    })
}

fn founded(workspace: &Workspace) -> Result<(), String> {
    let descriptor = match workspace.joined() {
        true => Some(workspace.descriptor().sentence()?),
        false => None,
    };
    let founded = serde_json::json!({
        "network": descriptor.as_ref().map(|descriptor| &descriptor.network),
        "time": descriptor.as_ref().map(|descriptor| descriptor.time),
    });
    println!("{founded}");
    Ok(())
}

fn stopped_starting() {
    tracing::info!(
        target: "ducktape::node",
        event = "node_stopped",
        reason = "signal",
        "the node stopped before it was up"
    );
}

fn client_runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .sentence()
}

fn address(workspace: &Workspace) -> Result<String, String> {
    match workspace.http() {
        Err(node_home::Error::Io { error, .. }) if error.kind() == ErrorKind::NotFound => {
            Err(format!(
                "no node has come up in {} yet: `ducktape run` starts one there, and --node names one that runs elsewhere",
                workspace.dir().display()
            ))
        }
        answered => Ok(format!("http://{}", answered.sentence()?)),
    }
}

fn client(workspace: &Workspace, node: Option<String>) -> Result<Client, String> {
    let base = match node {
        Some(url) => url,
        None => address(workspace)?,
    };
    let client = Client::new(base);
    Ok(match workspace.identity() {
        Ok(identity) => client.asking_as(identity),
        Err(_) => client,
    })
}

async fn reading(workspace: &Workspace, client: Client) -> Result<Client, String> {
    use commonware_cryptography::{Signer as _, ed25519::PrivateKey};
    let holds_a_wallet = keystore::wallet::active_user_key(workspace.dir()).is_ok();
    let reads_by_its_wallet = workspace.identity().is_err() && holds_a_wallet;
    if !reads_by_its_wallet {
        return Ok(client);
    }
    let nobody = PrivateKey::from_seed(salt());
    let status = client.status().await.sentence()?;
    let closed = node_client::carrier::closed(&client, &nobody, &status).await;
    match closed.sentence()? {
        true => Ok(client.asking_as(signer(workspace)?)),
        false => Ok(client),
    }
}

async fn talk(workspace: &Workspace, client: &Client, verb: Verb) -> Result<(), String> {
    match verb {
        #[cfg(unix)]
        Verb::Core { verb } => voted::talk(workspace, client, verb).await,
        Verb::Status => {
            let status = client.status().await.sentence()?;
            println!("network   {}", status.network);
            println!("height    {}", status.height);
            println!("tip       {}", hex::encode(status.tip));
            println!("root      {}", hex::encode(status.root.0));
            println!(
                "epoch     {} (length {})",
                status.epoch, status.epoch_length
            );
            println!("blocks    one every {} ms", status.block_time_ms);
            println!("founded   {} (unix ms)", status.time);
            println!("identity  {}", hex::encode(&status.identity));
            println!("contract  {}", status.contract);
            if let Ok(Some(door)) = client.halo_door().await {
                println!("door      {}", entrance(&door));
                if door.kept_from_beside.0 {
                    println!("beside    {KEPT_FROM_BESIDE}");
                }
            }
            let roles: Vec<String> = status
                .roles
                .iter()
                .map(|(role, program)| format!("{role} {program}"))
                .collect();
            println!("roles     {}", roles.join(", "));
            Ok(())
        }
        Verb::Submit {
            program,
            payload,
            preconfirm,
            land,
        } => {
            let status = client.status().await.sentence()?;
            let key = signer(workspace)?;
            let frame = Frame::sign_as(
                CLIENT,
                &key,
                status.network.as_bytes(),
                status.anchor(),
                Some(salt()),
                &program,
                bytes(payload)?,
            );
            let preconfirm = match preconfirm {
                true => Preconfirm::On,
                false => Preconfirm::Off,
            };
            if land {
                return submit_landed(client, &frame, preconfirm).await;
            }
            let id = frame.body.submission().id();
            match client.submit(frame.encode(), preconfirm).await.sentence()? {
                Submitted::Pooled => println!("pooled {}", hex::encode(id)),
                Submitted::Preconfirmed(receipt) => print_receipt("preconfirmed", receipt),
            }
            Ok(())
        }
        Verb::Op {
            program,
            op,
            preconfirm,
            land,
        } => {
            let key = signer(workspace)?;
            let interface = json::followed(workspace, client, || Ok(key.clone()), &program).await?;
            let payload = interface.encode_op(&json::given(&op, "op")?).sentence()?;
            let status = client.status().await.sentence()?;
            let frame = Frame::sign_as(
                CLIENT,
                &key,
                status.network.as_bytes(),
                status.anchor(),
                Some(salt()),
                &program,
                payload.clone(),
            );
            let sent = json::Sent {
                interface: &interface,
                program: &program,
                payload: &payload,
            };
            let told = match (land, preconfirm) {
                (true, true) => sent.preconfirm_land(client, &frame).await?,
                (true, false) => sent.land(client, &frame).await?,
                (false, true) => sent.submit(client, &frame, Preconfirm::On).await?,
                (false, false) => sent.submit(client, &frame, Preconfirm::Off).await?,
            };
            json::print(&told);
            Ok(())
        }
        Verb::Schema { program, part } => {
            let ask = Ask::of(
                program,
                part.op,
                part.query,
                Some(part.whole),
                Some(part.guide),
                part.heading,
            )?;
            let node = told::Node {
                workspace,
                client,
                signer: || reader(workspace),
            };
            let told = told::answer(&node, ask).await?;
            println!("{}", serde_json::to_string_pretty(&told).sentence()?);
            Ok(())
        }
        Verb::Ended { id } => {
            let codes = told::Node {
                workspace,
                client,
                signer: || reader(workspace),
            };
            let said = under_way::by_command(&id);
            json::print(&under_way::ended(client, &codes, &id, said).await?);
            Ok(())
        }
        Verb::Encode { program, op, raw } => {
            let signer = || reader(workspace);
            let interface = json::followed(workspace, client, signer, &program).await?;
            let bytes = interface.encode_op(&json::given(&op, "op")?).sentence()?;
            if raw {
                return emit(&bytes);
            }
            println!("{}", hex::encode(bytes));
            Ok(())
        }
        Verb::Decode { program, hex } => {
            let bytes = op_bytes(&hex)?;
            let signer = || reader(workspace);
            let interface = json::followed(workspace, client, signer, &program).await?;
            json::print(&interface.decode_op(&bytes).sentence()?);
            Ok(())
        }
        Verb::Query {
            program,
            query,
            raw,
            confirmed,
        } => {
            let Some(query) = query else {
                let request = bytes(raw.flatten())?;
                let status = client.status().await.sentence()?;
                let key = signer(workspace)?;
                let answer =
                    json::ask(client, &key, &status, &program, request, layer(confirmed)).await?;
                return emit(&answer);
            };
            let key = signer(workspace)?;
            let interface = json::followed(workspace, client, || Ok(key.clone()), &program).await?;
            let request = interface
                .encode_query(&json::given(&query, "query")?)
                .sentence()?;
            let status = client.status().await.sentence()?;
            let answer =
                json::ask(client, &key, &status, &program, request, layer(confirmed)).await?;
            json::print(&json::reply(&interface, &program, &answer)?);
            Ok(())
        }
        Verb::Fork(ForkVerb::As {
            signer,
            program,
            op,
            preconfirm,
            land,
        }) => {
            let asker = || workspace.identity().sentence();
            let interface = json::followed(workspace, client, asker, &program).await?;
            let payload = interface.encode_op(&json::given(&op, "op")?).sentence()?;
            let status = client.status().await.sentence()?;
            let anchor = status.anchor();
            let body = node::Body {
                scheme: abi::Scheme::Ed25519,
                signer: hex::decode(&signer).sentence()?,
                network: status.network.into_bytes(),
                anchor,
                salt: Some(salt()),
                target: program.clone(),
                payload: payload.clone(),
                client: Some(CLIENT.to_owned()),
            };
            let sent = json::Sent {
                interface: &interface,
                program: &program,
                payload: &payload,
            };
            let told = match (land, preconfirm) {
                (true, _) => sent.land_played(client, &body).await?,
                (false, true) => sent.play(client, &body, Preconfirm::On).await?,
                (false, false) => sent.play(client, &body, Preconfirm::Off).await?,
            };
            json::print(&told);
            Ok(())
        }
        Verb::Fork(ForkVerb::Advance { height }) => {
            let reached = client.advance(height).await.sentence()?;
            println!("{reached}");
            Ok(())
        }
        Verb::Mcp => {
            let live = mcp::Live::seat(workspace, client, signer(workspace)?).await?;
            let input = tokio::io::BufReader::new(tokio::io::stdin());
            mcp::serve(&live, input, tokio::io::stdout())
                .await
                .sentence()
        }
        #[cfg(unix)]
        Verb::Service(_) => unreachable!("handled before the client is built"),
        #[cfg(unix)]
        Verb::Join { .. }
        | Verb::Start { .. }
        | Verb::Stop
        | Verb::Watch
        | Verb::Remove { .. }
        | Verb::Nodes
        | Verb::Get { .. } => {
            unreachable!("handled before the client is built")
        }
        Verb::Blob(BlobVerb::Get { id }) => match client.blob(blob_id(&id)?).await.sentence()? {
            Some(framed) => emit(&framed),
            None => Err("absent".into()),
        },
        Verb::Blob(BlobVerb::Put { files, kind, wait }) => {
            put_blobs(workspace, client, files, &kind, wait).await
        }
        Verb::Blob(BlobVerb::Read { id, to, streams }) => {
            read_file(client, blob_id(&id)?, to, streams).await
        }
        Verb::Blob(BlobVerb::Missing) => {
            let mut ask = noded::wire::MissingAsk {
                after: None,
                limit: noded::wire::MOST_LISTED,
            };
            loop {
                let page = client.blobs_missing(&ask).await.sentence()?;
                for id in page.missing {
                    println!("{}", blob_text(&id));
                }
                if page.next.is_none() {
                    return Ok(());
                }
                ask.after = page.next;
            }
        }
        Verb::Changes { program } => {
            let mut changes = client.changes(&program).await.sentence()?;
            while let Some(change) = changes.next().await {
                let change = change.sentence()?;
                for (key, value) in change.writes {
                    let value = value.map(hex::encode).unwrap_or_else(|| "-".into());
                    let (height, key) = (change.height, hex::encode(key));
                    let is_read = out::print(format_args!("{height}\t{key}\t{value}\n"));
                    if !is_read {
                        return Ok(());
                    }
                }
            }
            Ok(())
        }
        Verb::Programs => {
            for (program, code) in client.programs().await.sentence()? {
                println!("{program}\t{}", blob_text(&code));
            }
            Ok(())
        }
        Verb::Logs => {
            for line in client.logs().await.sentence()? {
                println!("{line}");
            }
            Ok(())
        }
        Verb::LogFilter { directives } => {
            let frame = admin(workspace, client, Admin::LogFilter(directives)).await?;
            client.admin(frame).await.sentence()
        }
        Verb::Shutdown => {
            let frame = admin(workspace, client, Admin::Shutdown).await?;
            client.admin(frame).await.sentence()
        }
        Verb::Metrics => {
            print!("{}", client.metrics().await.sentence()?);
            Ok(())
        }
        Verb::Invite { hours } => {
            let status = client.status().await.sentence()?;
            let identity = workspace.identity().sentence()?;
            seated_validator(client, &identity).await?;
            let grant = Grant {
                network: status.network.into_bytes(),
                nonce: nonce(),
                expires: now_ms()? + hours * 3_600_000,
            };
            println!(
                "{}",
                hex::encode(abi::encode(&node_home::invite(&identity, grant)))
            );
            Ok(())
        }
        Verb::Card => {
            let card = client.card().await.sentence()?;
            println!("{}", hex::encode(abi::encode(&card)));
            Ok(())
        }
        Verb::Link { invite } => {
            let invite = invite.then(Invited::mint);
            let card = link::card(client).await?;
            let status = client.status().await.sentence()?;
            let (reader, invites) = (reader(workspace)?, invite.is_some());
            let leads = link::leads(client, &reader, &status, &card, invites).await?;
            let link = link::written(&card, invite, &leads)?;
            if let Some(invite) = invite {
                let op = serde_json::json!({ "invite": { "key": hex::encode(invite.key()) } });
                identity_landed(workspace, client, &status, &op).await?;
            }
            println!("{link}");
            if let Some(said) = link::said_of(&leads, &card, invites) {
                eprintln!("{said}");
            }
            Ok(())
        }
        Verb::Access => {
            let pass = Pass::read(&client.access().await.sentence()?).sentence()?;
            let pass = Pass::inviting(pass.signed);
            let invite = pass.invite_key().ok_or("a new invite holds no key")?;
            let status = client.status().await.sentence()?;
            let op = serde_json::json!({ "invite": { "key": hex::encode(invite) } });
            identity_landed(workspace, client, &status, &op).await?;
            println!("{}", pass.linked());
            if pass.signed.access.coordinators.is_empty() {
                eprintln!(
                    "This network names no coordinator, so this invite leads nobody here: it works \
                     only on a device that already opened this node by its address. `ducktape link \
                     --invite` prints a link that leads a new device here from the same Wi-Fi or \
                     private network."
                );
            }
            Ok(())
        }
        Verb::InviteComputer { owner } => {
            let pass = Pass::read(&client.access().await.sentence()?).sentence()?;
            let invite = Invited::mint();
            let status = client.status().await.sentence()?;
            let reader = reader(workspace)?;
            let access = pass.signed;
            let text =
                link::for_a_computer(workspace, client, &reader, &status, access, invite).await?;
            let named = serde_json::json!({ "key": hex::encode(invite.key()), "owner": owner });
            let op = serde_json::json!({ "invite_node": named });
            let made = identity_landed(workspace, client, &status, &op).await?;
            let join = made["returned"]["join"].as_str();
            let join = join.ok_or_else(|| format!("identity answered no command: {made}"))?;
            println!("{join} '{text}'");
            eprintln!(
                "Paste this at the terminal of the computer to add. It works once, for the first \
                 computer that runs it, so give it to nobody but whoever sits there."
            );
            Ok(())
        }
        Verb::Account { name, access } => {
            let status = client.status().await.sentence()?;
            let key = signer(workspace)?;
            let op = json::account(&key, &status.network, &name, access);
            let landed = identity_landed(workspace, client, &status, &op).await?;
            println!("{}", landed["returned"]);
            Ok(())
        }
        Verb::Device(verb) => device::talk(workspace, client, verb).await,
        Verb::WithdrawInvite { invite } => {
            let identity = workspace.identity().sentence()?;
            let withdraw = withdrawal(&invite, identity.public_key().as_ref())?;
            let (height, _) = membership(workspace, client, withdraw).await?;
            println!("invite withdrawn at block {height}");
            Ok(())
        }
        Verb::Vote(verb) => {
            let rollback = verb.rollback();
            let print = matches!(
                verb,
                VoteVerb::Programs(ProgramsVote::ScheduleOver { print: true, .. })
            );
            let motion = motion(workspace, client, verb).await?;
            if let (true, Some((_, op))) = (print, &motion.role) {
                println!("{}", hex::encode(op));
                return Ok(());
            }
            lineage::checked(workspace, client, motion.role.as_ref(), rollback).await?;
            let vote = serde_json::json!({ "vote": motion.json });
            let (height, answered) = membership(workspace, client, vote.clone()).await?;
            let voted = &answered["returned"];
            match (voted.as_str(), voted.get("counted")) {
                (Some("enacted"), _) if motion.role.is_some() => {
                    let decision = decision(workspace, client, &vote["vote"]).await?;
                    println!("{}", became(height, &decision)?);
                }
                (Some("enacted"), _) => println!("enacted at block {height}"),
                (_, Some(counted)) => println!("{}", stands(height, counted)),
                _ => println!("voted at block {height}; valset answered {answered}"),
            }
            Ok(())
        }
        Verb::Leave => {
            let node = workspace.identity().sentence()?;
            let halo = workspace.halo_beside().sentence()?;
            let keys: Vec<_> = [Some(&node), halo.as_ref()].into_iter().flatten().collect();
            let speaker = Speaker {
                dir: workspace.dir(),
                client,
                name: CLIENT,
            };
            match speaker.takes_out(&keys).await.sentence()? {
                Some(height) => println!("left at block {height}"),
                None => println!("this computer is not in the network"),
            }
            Ok(())
        }
        Verb::Halo { halo } => register_halo(workspace, client, halo).await,
        Verb::ClearHalo => {
            let clear = serde_json::json!("clear_halo");
            let (height, _) = membership(workspace, client, clear).await?;
            println!("halo address cleared at block {height}");
            Ok(())
        }
        Verb::Wallet(WalletVerb::Consent {
            account,
            key,
            scheme,
            network,
            expires,
            node_key,
        }) => {
            let key = key.map(hex::decode).transpose().sentence()?;
            let signer: Arc<dyn Signer> = match node_key {
                true => Arc::new(workspace.identity().sentence()?),
                false => signer(workspace)?,
            };
            let asked = json::Consenting {
                account,
                key,
                scheme: scheme.map(keyscheme::KeyScheme::scheme),
                network,
                expires,
            };
            json::print(&json::consent(workspace, client, &signer, asked).await?);
            Ok(())
        }
        Verb::Sign {
            namespace,
            target,
            payload,
        } => {
            let status = client.status().await.sentence()?;
            let key = signer(workspace)?;
            let frame = Frame::sign_in(
                namespace.as_bytes(),
                &key,
                status.network.as_bytes(),
                status.anchor(),
                Some(salt()),
                &target,
                bytes(payload)?,
            )
            .ok_or_else(|| {
                format!("{namespace} is a namespace the node reads frames in: sign under another")
            })?;
            emit(&frame.encode())
        }
        Verb::Version
        | Verb::Session
        | Verb::TakesOver { .. }
        | Verb::Prepare { .. }
        | Verb::Identity { .. }
        | Verb::Init { .. }
        | Verb::Enroll { .. }
        | Verb::Run(_)
        | Verb::Founded
        | Verb::Seal { .. }
        | Verb::Open(_)
        | Verb::Fork(ForkVerb::New { .. })
        | Verb::Wallet(_) => unreachable!("handled before the client is built"),
    }
}

fn serve_session() -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    runtime
        .block_on(async {
            let mut stdin = tokio::io::stdin();
            let mut stdout = tokio::io::stdout();
            session::wire::serve(&mut stdin, &mut stdout, host::serve_crypto).await
        })
        .map_err(|error| error.to_string())
}

async fn read_file(
    client: &Client,
    id: BlobId,
    to: PathBuf,
    streams: Option<NonZeroUsize>,
) -> Result<(), String> {
    let Some(body) = client.blob_body(id).await.sentence()? else {
        return Err("absent".into());
    };
    let object: blob::parts::Object = abi::decode(&body).map_err(|refusal| refusal.sentence)?;
    let chunks_its_size_takes = object.size.div_ceil(blob::parts::SIZE);
    let laid_as_parts = object.chunks.len() as u64 == chunks_its_size_takes;
    if !laid_as_parts {
        return Err(format!(
            "{} lists {} chunks for {} bytes, which take {chunks_its_size_takes}",
            blob_text(&id),
            object.chunks.len(),
            object.size
        ));
    }
    let leaves = object
        .chunks
        .iter()
        .enumerate()
        .map(|(index, chunk)| {
            let offset = index as u64 * blob::parts::SIZE;
            node_client::Leaf {
                id: *chunk,
                offset,
                len: object.size.saturating_sub(offset).min(blob::parts::SIZE),
            }
        })
        .collect();
    let streams = streams
        .or_else(|| std::thread::available_parallelism().ok())
        .unwrap_or(NonZeroUsize::MIN);
    match client.read_leaves(leaves, to, streams).await {
        Ok(()) => Ok(()),
        Err(node_client::Error::Missing(missing)) => {
            for id in &missing {
                eprintln!("missing {}", blob_text(id));
            }
            Err(format!(
                "the node lacks {} of the file's chunks",
                missing.len()
            ))
        }
        Err(error) => Err(error.to_string()),
    }
}

async fn put_blobs(
    workspace: &Workspace,
    client: &Client,
    files: Vec<PathBuf>,
    kind: &str,
    wait: bool,
) -> Result<(), String> {
    let mut entries = Vec::with_capacity(files.len());
    for file in &files {
        entries.push(blob::file_entry(kind, file).map_err(|refusal| refusal.sentence)?);
    }
    let put = Put::signed(workspace, client, entries.clone()).await?;
    let uploads = files
        .into_iter()
        .map(|path| Upload {
            kind: kind.to_owned(),
            path,
        })
        .collect();
    let ids = || {
        for entry in &entries {
            println!("{}", blob_text(&entry.id));
        }
    };
    if !wait {
        client.put_blobs(&put.frame, uploads).await.sentence()?;
        ids();
        return Ok(());
    }
    let (height, receipt) = client.land_blobs(&put.frame, uploads).await.sentence()?;
    ids();
    let bundle = Put::bundle(receipt)?;
    println!("bundle {bundle} put at block {height}");
    let since = put.held(client, bundle).await?;
    println!("bundle {bundle} held since block {since}");
    Ok(())
}

/// A put of blobs, signed by the workspace's active key.
struct Put {
    program: ProgramId,
    key: Arc<dyn Signer>,
    frame: Frame,
}

impl Put {
    async fn signed(
        workspace: &Workspace,
        client: &Client,
        blobs: Vec<blob::contract::Entry>,
    ) -> Result<Self, String> {
        let status = client.status().await.sentence()?;
        let program = status.roles.bound(role::BLOBS);
        let program = program.map_err(|refusal| refusal.sentence)?.clone();
        let key = signer(workspace)?;
        let frame = Frame::sign_as(
            CLIENT,
            &key,
            status.network.as_bytes(),
            status.anchor(),
            Some(salt()),
            &program,
            abi::encode(&blob::contract::Op::Put { blobs }),
        );
        Ok(Self {
            program,
            key,
            frame,
        })
    }

    fn bundle(receipt: Receipt) -> Result<u64, String> {
        match receipt.outcome {
            Outcome::Applied { output } => abi::decode(&output).map_err(|refusal| refusal.sentence),
            Outcome::Rejected(refusal) => Err(format!("{}: {}", refusal.reason, refusal.sentence)),
        }
    }

    async fn held(&self, client: &Client, bundle: u64) -> Result<u64, String> {
        client
            .held(&self.program, bundle, &self.key)
            .await
            .sentence()
    }
}

async fn submit_landed(
    client: &Client,
    frame: &Frame,
    preconfirm: Preconfirm,
) -> Result<(), String> {
    let pooled = client.pool(frame, preconfirm).await.sentence()?;
    println!("pooled {}", hex::encode(frame.body.submission().id()));
    if let Some(receipt) = pooled.prediction {
        print_receipt("preconfirmed", receipt);
    }
    let (height, receipt) = match client.landed(frame, pooled.heads).await {
        Ok(landed) => landed,
        Err(node_client::Error::Unlanded) => {
            println!("unlanded");
            return Ok(());
        }
        Err(error) => return Err(error.to_string()),
    };
    let id = frame.body.submission().id();
    match under_way::end(client, id, height, &receipt).await? {
        None => print_receipt(&format!("landed {height}"), receipt),
        Some(TxEnd::Waits) => {
            let said = under_way::by_command(&hex::encode(id));
            println!("landed {height} under way: {said}");
        }
        Some(TxEnd::Ended {
            height: at,
            outcome,
        }) => print_receipt(
            &format!("landed {height} ended {at}"),
            Receipt { outcome, ..receipt },
        ),
    }
    Ok(())
}

fn print_receipt(at: &str, receipt: Receipt) {
    match receipt.outcome {
        Outcome::Applied { output } => println!("{at} applied {}", hex::encode(output)),
        Outcome::Rejected(refusal) => {
            println!("{at} rejected {}: {}", refusal.reason, refusal.sentence)
        }
    }
    for event in receipt.events {
        println!("event {}", hex::encode(event));
    }
}

async fn register_halo(workspace: &Workspace, client: &Client, halo: String) -> Result<(), String> {
    let set_halo = serde_json::json!({ "set_halo": { "halo": halo } });
    let (height, _) = membership(workspace, client, set_halo).await?;
    println!("halo address registered at block {height}");
    Ok(())
}

/// An invite is read as one of a seated validator's grants, so no other node prints one.
async fn seated_validator(client: &Client, identity: &dyn Signer) -> Result<(), String> {
    let asked = abi::encode(&carrier::Read::Valset(carrier::valset::Read::Validators));
    let status = client.status().await.sentence()?;
    let answer = json::ask(
        client,
        identity,
        &status,
        carrier::PROGRAM,
        asked,
        Layer::Confirmed,
    )
    .await?;
    let carrier::Answer::Valset(carrier::valset::Answer::Validators(validators)) =
        abi::decode(&answer).map_err(|refusal| refusal.sentence)?
    else {
        return Err("the validators program answered Validators with something else".to_owned());
    };
    let key = identity.public_key();
    match validators.contains(&key) {
        true => Ok(()),
        false => {
            Err("only a validator's node signs invites, and this node is a resident".to_owned())
        }
    }
}

async fn identity_landed(
    workspace: &Workspace,
    client: &Client,
    status: &Status,
    op: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let program = (status.roles.bound(role::IDENTITY)).map_err(|refusal| refusal.sentence)?;
    let interface = json::of_role(workspace, client, status, role::IDENTITY).await?;
    let payload = interface.encode_op(op).sentence()?;
    let frame = Frame::sign_as(
        CLIENT,
        &signer(workspace)?,
        status.network.as_bytes(),
        status.anchor(),
        Some(salt()),
        program,
        payload.clone(),
    );
    let sent = json::Sent {
        interface: &interface,
        program,
        payload: &payload,
    };
    sent.land(client, &frame).await
}

async fn membership(
    workspace: &Workspace,
    client: &Client,
    op: serde_json::Value,
) -> Result<(u64, serde_json::Value), String> {
    let status = client.status().await.sentence()?;
    let identity = workspace.identity().sentence()?;
    let role = status
        .roles
        .bound(role::VALIDATORS)
        .map_err(|refusal| refusal.sentence)?;
    let valset = json::of_role(workspace, client, &status, abi::role::VALIDATORS).await?;
    let payload = valset.encode_op(&op).sentence()?;
    let frame = Frame::sign_as(
        CLIENT,
        &identity,
        status.network.as_bytes(),
        status.anchor(),
        Some(salt()),
        role,
        payload.clone(),
    );
    let (height, receipt) = client.land(&frame).await.sentence()?;
    let output = landed_output(height, receipt)?;
    Ok((height, valset.returned(role, &payload, &output)))
}

fn landed_output(height: u64, receipt: Receipt) -> Result<Vec<u8>, String> {
    match receipt.outcome {
        Outcome::Applied { output } => Ok(output),
        Outcome::Rejected(refusal) => Err(format!(
            "refused at block {height}: {}: {}",
            refusal.reason, refusal.sentence
        )),
    }
}

async fn decision(
    workspace: &Workspace,
    client: &Client,
    motion: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let status = client.status().await.sentence()?;
    let identity = workspace.identity().sentence()?;
    let program = status
        .roles
        .bound(role::VALIDATORS)
        .map_err(|refusal| refusal.sentence)?;
    let valset = json::of_role(workspace, client, &status, role::VALIDATORS).await?;
    let asked = serde_json::json!({ "decision": { "motion": motion } });
    let Ok(request) = valset.encode_query(&asked) else {
        return Ok(serde_json::Value::Null);
    };
    let layer = Layer::Preconfirmed;
    let answer = json::ask(client, &identity, &status, program, request, layer).await?;
    json::reply(&valset, program, &answer)
}

fn stands(height: u64, counted: &serde_json::Value) -> String {
    let (votes, needed) = (&counted["votes"], &counted["needed"]);
    let is_passed = votes.as_u64() >= needed.as_u64();
    match is_passed {
        true => format!(
            "passed at block {height} with {votes} of {needed}; it is carried out by itself: one that seats a computer once that says it caught up, any other as the next epoch opens"
        ),
        false => format!("counted {votes} of {needed} at block {height}"),
    }
}

fn became(height: u64, decision: &serde_json::Value) -> Result<String, String> {
    let outcome = &decision["decision"]["outcome"];
    if let Some(refused) = outcome.get("refused") {
        let said = |field: &str| refused[field].as_str().unwrap_or_default().to_owned();
        return Err(format!(
            "enacted at block {height}, and its op was refused: {}: {}",
            said("code"),
            said("why")
        ));
    }
    Ok(match outcome.as_str() {
        Some("applied") => format!("enacted at block {height}, and its op applied"),
        Some("sent") => format!("enacted at block {height}; its op is not answered yet"),
        _ => format!("enacted at block {height}; valset does not say what became of its op"),
    })
}

struct Motion {
    json: serde_json::Value,
    role: Option<(String, Vec<u8>)>,
}

async fn motion(workspace: &Workspace, client: &Client, verb: VoteVerb) -> Result<Motion, String> {
    let key = |hex: String| hex::decode(&hex).map(|_| hex).sentence();
    let plain = |json: serde_json::Value| Motion { json, role: None };
    Ok(match verb {
        VoteVerb::Promote { key: member } => {
            plain(serde_json::json!({ "promote": { "key": key(member)? } }))
        }
        VoteVerb::Demote { key: member } => {
            plain(serde_json::json!({ "demote": { "key": key(member)? } }))
        }
        VoteVerb::Remove { key: member } => {
            plain(serde_json::json!({ "remove": { "key": key(member)? } }))
        }
        VoteVerb::Open => plain(serde_json::json!({ "door": { "open": true } })),
        VoteVerb::Close => plain(serde_json::json!({ "door": { "open": false } })),
        VoteVerb::Role { role, op, .. } => voted(role, bytes(op)?),
        VoteVerb::Queries { policy } => {
            plain(serde_json::json!({ "queries": { "policy": policy.spoken() } }))
        }
        VoteVerb::Protocol(vote) => plain(scheduled(workspace, client, vote).await?),
        VoteVerb::Programs(ProgramsVote::ScheduleOver { set, .. }) => {
            let status = client.status().await.sentence()?;
            let interface = json::of_role(workspace, client, &status, role::PROGRAMS).await?;
            let op = interface.encode_op(&set.op()?).sentence()?;
            voted(role::PROGRAMS.to_owned(), op)
        }
        VoteVerb::Motion { motion, .. } => declared(given_json(motion)?)?,
    })
}

async fn scheduled(
    workspace: &Workspace,
    client: &Client,
    vote: ProtocolVote,
) -> Result<serde_json::Value, String> {
    let unheard = vote.begins_where_no_node_says_what_it_runs();
    let status = client.status().await.sentence()?;
    let motion = vote.motion(&status)?;
    let Some(version) = unheard else {
        return Ok(motion);
    };
    let voter = workspace.identity().sentence()?;
    if status.identity != voter.public_key() {
        return Err(format!(
            "the vote says that your own node executes version {version}, and another node answers here: vote through the node of this workspace"
        ));
    }
    let node = client.build().await.sentence()?;
    this_node_executes(version, node.as_deref(), node_home::build_commit())?;
    let valset = json::of_role(workspace, client, &status, role::VALIDATORS).await?;
    let vouched = serde_json::json!({ "upgrade_vouched": motion["upgrade"] });
    let knows_it = valset
        .encode_op(&serde_json::json!({ "vote": vouched }))
        .is_ok();
    Ok(match knows_it {
        true => vouched,
        false => motion,
    })
}

fn this_node_executes(version: u64, node: Option<&str>, ours: Option<&str>) -> Result<(), String> {
    let (Some(node), Some(ours)) = (node, ours) else {
        return Err(format!(
            "the vote says that your node executes version {version}, and a build that names no commit cannot be told from another: build ducktape with DUCKTAPE_COMMIT set and run your node on it"
        ));
    };
    if node != ours {
        return Err(format!(
            "the vote says that your node executes version {version}, and your node runs {node} while this ducktape was built from {ours}: vote with the ducktape your node runs"
        ));
    }
    let newest = host::protocol::CURRENT;
    if version > newest {
        return Err(format!(
            "your node executes versions up to {newest} and would stop at version {version}: update it first"
        ));
    }
    Ok(())
}

fn declared(json: serde_json::Value) -> Result<Motion, String> {
    let role = match json.get("role") {
        None => None,
        Some(carried) => {
            let (Some(role), Some(op)) = (carried["role"].as_str(), carried["op"].as_str()) else {
                return Err("a role motion names its role and its op, the op as hex".to_owned());
            };
            Some((role.to_owned(), hex::decode(op).sentence()?))
        }
    };
    Ok(Motion { json, role })
}

fn voted(role: String, op: Vec<u8>) -> Motion {
    let json = serde_json::json!({ "role": { "role": role, "op": hex::encode(&op) } });
    Motion {
        json,
        role: Some((role, op)),
    }
}

fn registered_halo(text: &str) -> Result<String, String> {
    abi::carrier::valset::registered_halo(text).map_err(|refusal| refusal.sentence)?;
    Ok(text.to_owned())
}

fn permits(text: &str) -> Result<NonZeroUsize, String> {
    let count: NonZeroUsize = text.parse().sentence()?;
    noded::permits(count).sentence()
}

/// `sources`, where a node that joins by them finds the network again each time it starts.
fn leading_back(sources: Vec<Source>) -> Result<Vec<Source>, String> {
    match sources.iter().any(Source::leads_back) {
        true => Ok(sources),
        false => Err(
            "this link leads to a computer on its own network alone, and a node that joins by it \
             would not find the network again once either has another address: join by that \
             computer's address, as `ducktape run --join http://<its address>:<its port>`, or have \
             the network list a coordinator first"
                .to_owned(),
        ),
    }
}

fn joined_first(
    workspace: &Workspace,
    sources: Vec<Source>,
    join: JoinArgs,
    flags: &Settings,
    told: impl Fn(Joining) + Send,
) -> Result<bool, String> {
    let invite = join.invite.map(|hex| decode_invite(&hex)).transpose()?;
    noded::settle_sockets(workspace, flags).sentence()?;
    let settings = workspace.settings().sentence()?;
    let bound = flags.halo.or(settings.halo);
    let halo = join.halo_address.or_else(|| halo_bound(bound?.at()));
    let log = flags.log.clone().or(settings.log);
    Runner::new(runtime_config(workspace)).start(|context| async move {
        Logs::install(log.as_deref())?;
        let mut signalled = Box::pin(signalled().sentence()?);
        let joining = noded::join(
            Steady::new(context),
            workspace,
            sources,
            join.address,
            halo,
            invite,
            told,
        );
        tokio::select! {
            joined = joining => joined.sentence().map(|()| false),
            () = &mut signalled => {
                stopped_starting();
                Ok(true)
            }
        }
    })
}

enum SetUpEnded {
    Stopped,
    Founded(std::net::TcpListener),
}

#[cfg(unix)]
fn handed_sockets() -> Result<node_home::service::Handed, String> {
    node_home::service::handed()
}

#[cfg(unix)]
fn kept_http(workspace: &Workspace) -> Option<SocketAddr> {
    node_home::service::kept_http(workspace)
}

#[cfg(not(unix))]
fn kept_http(_: &Workspace) -> Option<SocketAddr> {
    None
}

#[cfg(not(unix))]
fn handed_sockets() -> Result<node_home::service::Handed, String> {
    Ok(node_home::service::Handed {
        http: None,
        hold: None,
    })
}

#[allow(clippy::too_many_arguments)]
fn set_up_first(
    workspace: &Workspace,
    code: noded::SetupCode,
    programs: Option<PathBuf>,
    page: Option<&Path>,
    pairing: Option<noded::Pairing>,
    flags: &Settings,
    activated: Option<std::net::TcpListener>,
    hold: &Hold,
) -> Result<SetUpEnded, String> {
    let programs = programs_of(programs)?;
    let (http, halo) = noded::settle_sockets(workspace, flags).sentence()?;
    let http = match activated {
        Some(http) => http,
        None => {
            let named = http.at();
            http.tcp()
                .map_err(|error| format!("--http {named}: {error}"))?
        }
    };
    let kept = http.try_clone().sentence()?;
    let at = http.local_addr().sentence()?;
    workspace.write_http(at).sentence()?;
    let ink = Ink::of_stdout();
    let address = format!("http://{}", reached_from_another_computer(at));
    let settings = workspace.settings().sentence()?;
    let log = flags.log.clone().or(settings.log);
    let ended = Runner::new(runtime_config(workspace)).start(|context| async move {
        Logs::install(log.as_deref())?;
        let mut signalled = Box::pin(signalled().sentence()?);
        let web = noded::Web::start(workspace, page, pairing);
        let code_shown = code.to_string();
        print!("{}", waiting_to_be_set_up(&ink, &address, &code_shown));
        hold.serving().sentence()?;
        let setting_up = noded::set_up(
            Steady::new(context),
            workspace,
            http,
            halo.at(),
            &programs,
            code,
            web,
        );
        let ended = tokio::select! {
            set_up = setting_up => Some(set_up),
            () = &mut signalled => None,
        };
        match ended {
            Some(set_up) => {
                let set_up = set_up.sentence()?;
                let founding_goes_on = workspace.founding_goes_on().sentence()?;
                if !founding_goes_on {
                    workspace.forget_setup_code().sentence()?;
                }
                let key = workspace.identity_path();
                print!("{}", set_up_here(&ink, &set_up, &key));
                Ok::<Option<noded::SetUp>, String>(Some(set_up))
            }
            None => {
                stopped_starting();
                Ok(None)
            }
        }
    })?;
    Ok(match ended {
        None => SetUpEnded::Stopped,
        Some(noded::SetUp::Founded { .. }) => SetUpEnded::Founded(kept),
    })
}

struct Ink {
    styled: bool,
}

impl Ink {
    fn of_stdout() -> Ink {
        use std::io::IsTerminal as _;
        Ink {
            styled: std::io::stdout().is_terminal(),
        }
    }

    fn styled(&self, style: &str, text: &str) -> String {
        match self.styled {
            true => format!("\x1b[{style}m{text}\x1b[0m"),
            false => text.to_owned(),
        }
    }

    fn bold(&self, text: &str) -> String {
        self.styled("1", text)
    }

    fn dim(&self, text: &str) -> String {
        self.styled("2", text)
    }

    fn done(&self, text: &str) -> String {
        self.styled("32", text)
    }
}

fn reached_from_another_computer(bound: SocketAddr) -> SocketAddr {
    if !bound.ip().is_unspecified() {
        return bound;
    }
    let ip = [("0.0.0.0:0", "192.0.2.1:9"), ("[::]:0", "[2001:db8::1]:9")]
        .into_iter()
        .find_map(|(from, toward)| {
            let socket = std::net::UdpSocket::bind(from).ok()?;
            socket.connect(toward).ok()?;
            Some(socket.local_addr().ok()?.ip())
        });
    SocketAddr::new(
        ip.unwrap_or(std::net::Ipv4Addr::LOCALHOST.into()),
        bound.port(),
    )
}

fn waiting_to_be_set_up(ink: &Ink, address: &str, code: &str) -> String {
    let opened = format!(
        "  {}     {}\n\n  {}\n  {}\n",
        ink.dim("Open"),
        ink.bold(&format!("{address}/#setup={code}")),
        "Open the link in a browser, or in the Ducktape app choose",
        "Set up a new node → Another computer and enter the address and the code.",
    );
    format!(
        "\n  {}\n\n  {}  {}\n  {}     {}\n{opened}  {}\n\n",
        ink.bold("ducktape · a new node, waiting to be set up"),
        ink.dim("Address"),
        ink.bold(address),
        ink.dim("Code"),
        ink.bold(code),
        ink.dim("Leave this running. Running it again keeps the same address."),
    )
}

fn own_page(web: Option<PathBuf>) -> Result<Option<PathBuf>, String> {
    if web.is_some() {
        return Ok(web);
    }
    let binary = std::env::current_exe().sentence()?;
    let beside = binary.parent().ok_or("the binary sits in no folder")?;
    let beside = beside.join("web");
    Ok(beside.is_dir().then_some(beside))
}

fn set_up_here(ink: &Ink, set_up: &noded::SetUp, key: &std::path::Path) -> String {
    let (said, reached) = match set_up {
        noded::SetUp::Founded { network, halo } => (
            format!("{network} is founded. This computer is its node."),
            match halo {
                Some(at) => format!("Members reach it at {at}"),
                None => "No direct address is published for this node.".to_owned(),
            },
        ),
    };
    format!(
        "  {} {}\n    {}\n\n  {}\n    {}\n    {}\n    {}\n\n",
        ink.done("✓"),
        ink.bold(&said),
        ink.dim(&reached),
        ink.bold("Back up this node's key now:"),
        key.display(),
        "It is the network's only validator key. If it is lost, the network stops for good.",
        "Whoever holds a copy can decide for the network, so keep it private.",
    )
}

fn at_most(within: std::time::Duration) -> String {
    match within.as_secs() {
        seconds @ 0..120 => format!("{seconds} seconds"),
        seconds => format!("{} minutes", seconds.div_ceil(60)),
    }
}

fn joining_here(ink: &Ink, stage: &Joining, workspace: &Path) -> String {
    let (network, height) = match stage {
        Joining::Seating { network, within } => {
            let within = at_most(*within);
            return format!(
                "  {network} gives this computer its seat as its next epoch begins, within {within}.\n"
            );
        }
        Joining::Receiving => {
            return "  Receiving the network's state and making its programs ready to run.\n"
                .to_owned();
        }
        Joining::Joined { network, height } => (network, height),
    };
    let keep = match cfg!(unix) {
        true => format!(
            "  {}\n    ducktape --workspace \"{}\" service install\n\n",
            ink.bold("To keep it running by itself, stop it here with Ctrl-C, then:"),
            workspace.display()
        ),
        false => String::new(),
    };
    format!(
        "\n  {} {}\n    {}\n\n{keep}",
        ink.done("✓"),
        ink.bold(&format!(
            "This computer has joined {network}, at block {height}."
        )),
        ink.dim("It follows the network for as long as this runs."),
    )
}

fn programs_of(programs: Option<PathBuf>) -> Result<noded::Programs, String> {
    if let Some(folder) = programs {
        return Ok(noded::Programs::Folder(folder));
    }
    let binary = std::env::current_exe().sentence()?;
    let beside = binary.parent().ok_or("the binary sits in no folder")?;
    let beside = beside.join("programs");
    if beside.is_dir() {
        return Ok(noded::Programs::Folder(beside));
    }
    Ok(noded::Programs::Released)
}

fn halo_bound(bound: SocketAddr) -> Option<String> {
    registered_halo(&bound.to_string()).ok()
}

fn decode_invite(text: &str) -> Result<Invite, String> {
    let unread = |why: String| format!("that is no invite `ducktape invite` printed: {why}");
    let bytes = hex::decode(text).sentence().map_err(unread)?;
    abi::decode(&bytes).map_err(|refusal| unread(refusal.sentence))
}

fn withdrawal(invite: &Invite, node: &[u8]) -> Result<serde_json::Value, String> {
    if invite.issuer != node {
        return Err(format!(
            "node {} signed this invite, and only that node can withdraw it",
            hex::encode(&invite.issuer)
        ));
    }
    let nonce = hex::encode(invite.grant.nonce);
    Ok(serde_json::json!({ "withdraw_invite": { "nonce": nonce } }))
}

fn nonce() -> [u8; 16] {
    let mut nonce = [0; 16];
    rand_core::Rng::fill_bytes(&mut rand_core::UnwrapErr(rand::rngs::SysRng), &mut nonce);
    nonce
}

fn now_ms() -> Result<u64, String> {
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .sentence()?;
    Ok(since.as_millis() as u64)
}

fn salt() -> u64 {
    rand_core::Rng::next_u64(&mut rand_core::UnwrapErr(rand::rngs::SysRng))
}

async fn admin(workspace: &Workspace, client: &Client, verb: Admin) -> Result<Vec<u8>, String> {
    let status = client.status().await.sentence()?;
    let identity = workspace.identity().sentence()?;
    Ok(Frame::sign_as(
        CLIENT,
        &identity,
        status.network.as_bytes(),
        status.anchor(),
        None,
        noded::wire::ADMIN,
        abi::encode(&verb),
    )
    .encode())
}

fn wallet(workspace: &Workspace, verb: WalletVerb) -> Result<(), String> {
    match verb {
        WalletVerb::New { name, scheme } => {
            let minted =
                keystore::wallet::create(workspace.dir(), &name, scheme, &new_password()?)?;
            let wallet = minted.shown(|wallet, words| {
                println!("{}", wallet.pubkey);
                println!("{words}");
                eprintln!(
                    "these words are the key: keep them with this command, which asks for them and \
                     restores it: ducktape wallet import {name} --scheme {scheme}"
                );
                Ok::<(), String>(())
            })?;
            if let Some(line) = signs_with_another(&name, wallet.active.as_deref()) {
                println!("{line}");
            }
            Ok(())
        }
        WalletVerb::Import { name, scheme } => {
            let words = words()?;
            let password = new_password()?;
            let wallet =
                keystore::wallet::import(workspace.dir(), &name, scheme, &words, &password)?;
            println!("{}", wallet.pubkey);
            if let Some(line) = signs_with_another(&name, wallet.active.as_deref()) {
                println!("{line}");
            }
            Ok(())
        }
        WalletVerb::List => {
            for row in keystore::wallet::list(workspace.dir())? {
                let mark = if row.active { "*" } else { " " };
                let kind = row.kind.map(|kind| kind.to_string()).unwrap_or_default();
                println!("{mark} {}\t{}\t{}\t{kind}", row.name, row.pubkey, row.state);
            }
            Ok(())
        }
        WalletVerb::Use { name } => keystore::wallet::activate(workspace.dir(), &name),
        WalletVerb::Recipient => {
            println!("{}", sealed::recipient(workspace)?);
            Ok(())
        }
        WalletVerb::Consent { .. } => unreachable!("a consent asks the node, so talk signs it"),
    }
}

fn signs_with_another(name: &str, active: Option<&str>) -> Option<String> {
    let signs = match active {
        Some(active) if active == name => return None,
        Some(active) => format!("`{active}` stays the active wallet"),
        None => "no wallet is active".into(),
    };
    Some(format!(
        "{signs}: run `ducktape wallet use {name}` to sign with this one"
    ))
}

fn signer(workspace: &Workspace) -> Result<Arc<dyn Signer>, String> {
    static OPENED: Mutex<BTreeMap<PathBuf, Arc<dyn Signer>>> = Mutex::new(BTreeMap::new());
    let path = keystore::wallet::active_user_key(workspace.dir())?;
    let mut opened = OPENED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(signer) = opened.get(&path) {
        return Ok(signer.clone());
    }
    let signer = keystore::userkey::open_user_key_at(&path, &password()?)?;
    opened.insert(path, signer.clone());
    Ok(signer)
}

fn reader(workspace: &Workspace) -> Result<Arc<dyn Signer>, String> {
    match workspace.identity() {
        Ok(identity) => Ok(Arc::new(identity)),
        Err(_) => signer(workspace),
    }
}

fn password() -> Result<String, String> {
    match std::env::var("DUCKTAPE_PASSWORD") {
        Ok(password) => Ok(password),
        Err(_) => unseen("wallet password").interact().sentence(),
    }
}

fn new_password() -> Result<String, String> {
    match std::env::var("DUCKTAPE_PASSWORD") {
        Ok(password) => Ok(password),
        Err(_) => unseen("new wallet password")
            .with_confirmation("the same again", "the two are not the same; both again")
            .interact()
            .sentence(),
    }
}

fn words() -> Result<String, String> {
    use std::io::IsTerminal as _;
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return unseen("the key's words").interact().sentence();
    }
    let mut words = String::new();
    stdin.lock().read_to_string(&mut words).sentence()?;
    Ok(words)
}

fn unseen(prompt: &str) -> dialoguer::Password<'_> {
    dialoguer::Password::new().with_prompt(prompt)
}

fn layer(confirmed: bool) -> Layer {
    if confirmed {
        Layer::Confirmed
    } else {
        Layer::Preconfirmed
    }
}

fn op_bytes(hex: &str) -> Result<Vec<u8>, String> {
    hex::decode(hex.trim()).map_err(|error| format!("an op's bytes are hex: {error}"))
}

fn given_json(given: Option<PathBuf>) -> Result<serde_json::Value, String> {
    let words = given.as_deref().and_then(Path::to_str);
    let json = words.filter(|words| words.trim_start().starts_with(['{', '"']));
    if let Some(json) = json {
        return serde_json::from_str(json).sentence();
    }
    let file = given.filter(|path| path.as_os_str() != "-");
    serde_json::from_slice(&bytes(file)?).sentence()
}

fn bytes(path: Option<PathBuf>) -> Result<Vec<u8>, String> {
    match path {
        Some(path) => std::fs::read(path).sentence(),
        None => {
            let mut bytes = Vec::new();
            std::io::stdin().read_to_end(&mut bytes).sentence()?;
            Ok(bytes)
        }
    }
}

fn emit(bytes: &[u8]) -> Result<(), String> {
    out::emit(bytes).sentence()?;
    Ok(())
}

fn blob_text(id: &BlobId) -> String {
    let kind = match id.kind() {
        HashKind::Sha256 => "sha256",
        HashKind::Sha1 => "sha1",
    };
    format!("{kind}:{}", hex::encode(id.digest()))
}

fn blob_json(id: &BlobId) -> serde_json::Value {
    let text = blob_text(id);
    let (kind, digest) = text.split_once(':').unwrap_or((text.as_str(), ""));
    let mut named = serde_json::Map::new();
    named.insert(
        kind.to_owned(),
        serde_json::Value::String(digest.to_owned()),
    );
    serde_json::Value::Object(named)
}

fn blob_of(value: &serde_json::Value) -> Option<BlobId> {
    let (kind, digest) = value.as_object()?.iter().next()?;
    blob_id(&format!("{kind}:{}", digest.as_str()?)).ok()
}

fn blob_id(text: &str) -> Result<BlobId, String> {
    let (kind, digest) = text
        .split_once(':')
        .ok_or("a blob id is sha256:<hex> or sha1:<hex>")?;
    let digest = hex::decode(digest).sentence()?;
    match kind {
        "sha256" => Ok(BlobId::Sha256(
            digest
                .try_into()
                .map_err(|_| "a sha256 digest is 32 bytes")?,
        )),
        "sha1" => Ok(BlobId::Sha1(
            digest.try_into().map_err(|_| "a sha1 digest is 20 bytes")?,
        )),
        other => Err(format!("unknown hash kind {other}")),
    }
}

trait Sentence<T> {
    fn sentence(self) -> Result<T, String>;
}

impl<T, E: std::fmt::Display + 'static> Sentence<T> for Result<T, E> {
    fn sentence(self) -> Result<T, String> {
        self.map_err(|error| said(&error))
    }
}

fn said<E: std::fmt::Display + 'static>(error: &E) -> String {
    let unanswered = clients(error).and_then(unanswered);
    unanswered.unwrap_or_else(|| error.to_string())
}

fn clients(error: &dyn std::any::Any) -> Option<&node_client::Error> {
    if let Some(noded::Error::Client(error)) = error.downcast_ref() {
        return Some(error);
    }
    if let Some(program_client::Error::Client(error)) = error.downcast_ref() {
        return Some(error);
    }
    error.downcast_ref()
}

fn unanswered(error: &node_client::Error) -> Option<String> {
    let nobody_took_it = error.transient() == Some("source_unreachable");
    let node_client::Error::Http(error) = error else {
        return None;
    };
    if !nobody_took_it {
        return None;
    }
    let causes = std::iter::successors(error.source(), |&cause| cause.source());
    let why = causes.last()?;
    let at = error.url().map(|url| url.origin().ascii_serialization());
    let at = at.map(|node| format!(" at {node}")).unwrap_or_default();
    Some(format!(
        "no node answers{at} ({why}): `ducktape run` on its workspace starts it"
    ))
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use std::num::NonZeroUsize;

    use std::num::NonZeroU64;

    use std::io::{Read as _, Write as _};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{
        ArtifactSettings, Cli, ConsensusSettings, CpuList, Ink, LoadSettings, Place, ProgramsVote,
        Settings, Verb, VoteVerb, WalletVerb, client, halo_bound, op_bytes, set_up_here,
        withdrawal,
    };

    #[test]
    fn a_node_on_every_interface_shows_an_address_another_computer_can_type() {
        for bound in ["0.0.0.0:9100", "[::]:9100"] {
            let shown = super::reached_from_another_computer(bound.parse().unwrap());
            assert_eq!(shown.port(), 9100);
            assert!(!shown.ip().is_unspecified());
        }
        let named = "10.0.0.7:9100".parse().unwrap();
        assert_eq!(super::reached_from_another_computer(named), named);
    }

    #[test]
    fn every_command_names_a_node_that_is_not_running_and_what_starts_it() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = noded::Workspace::at(dir.path());
        let answers_nobody = tokio::net::TcpSocket::new_v4().unwrap();
        answers_nobody.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let address = answers_nobody.local_addr().unwrap();
        let client = node_client::Client::new(format!("http://{address}"));
        let runtime = super::client_runtime().unwrap();
        let keyless = || Err::<Arc<dyn keyscheme::Signer>, _>("no key".to_owned());
        let status = || runtime.block_on(client.status()).map(|_| ());
        let program = runtime.block_on(crate::json::running(&workspace, &client, keyless, "chat"));
        let named = format!("no node answers at http://{address} (");
        for said in [
            super::Sentence::sentence(status()).unwrap_err(),
            program.map(|_| ()).unwrap_err(),
            super::said(&noded::Error::Client(status().unwrap_err())),
        ] {
            assert!(said.starts_with(&named), "{said}");
            assert!(said.contains("`ducktape run`"), "{said}");
        }
        let unnamed = noded::Error::Client(status().unwrap_err().without_url());
        let said = super::said(&unnamed);
        assert!(said.starts_with("no node answers ("), "{said}");
    }

    #[test]
    fn a_command_with_no_node_to_ask_says_how_to_start_or_name_one() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = noded::Workspace::at(dir.path());
        let refused = client(&workspace, None).err().unwrap();
        let named = dir.path().display().to_string();
        for told in [named.as_str(), "`ducktape run`", "--node"] {
            assert!(refused.contains(told), "{refused}");
        }
        assert!(!refused.contains("os error"), "{refused}");
    }

    #[test]
    fn a_founded_node_names_its_key_and_what_losing_it_means() {
        let set_up = noded::SetUp::Founded {
            network: "pond".into(),
            halo: None,
        };
        let key = noded::Workspace::at("/srv/pond").identity_path();
        let said = set_up_here(&Ink { styled: false }, &set_up, &key);
        assert!(said.contains("/srv/pond/identity.key"), "{said}");
        assert!(said.contains("only validator key"), "{said}");
        assert!(said.contains("stops for good"), "{said}");
    }

    fn receipt(program: &str, outcome: abi::Outcome, nested: Vec<abi::Receipt>) -> abi::Receipt {
        abi::Receipt {
            program: program.into(),
            outcome,
            events: Vec::new(),
            nested,
        }
    }

    fn applied() -> abi::Outcome {
        abi::Outcome::Applied { output: vec![7] }
    }

    fn refused() -> abi::Outcome {
        abi::Outcome::Rejected(abi::Refusal::new("invalid_input", "the op does not read"))
    }

    fn answering(answers: Vec<(u16, Vec<u8>)>) -> (String, Arc<AtomicUsize>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(AtomicUsize::new(0));
        let counted = asked.clone();
        std::thread::spawn(move || {
            for (status, body) in answers {
                let (mut stream, _) = listener.accept().unwrap();
                let mut read = Vec::new();
                while !read.windows(4).any(|end| end == b"\r\n\r\n") {
                    let mut chunk = [0; 1024];
                    let n = stream.read(&mut chunk).unwrap();
                    read.extend_from_slice(&chunk[..n]);
                }
                counted.fetch_add(1, Ordering::SeqCst);
                let head = format!(
                    "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(&body).unwrap();
            }
        });
        (base, asked)
    }

    #[test]
    fn a_wallet_beside_an_active_one_says_which_of_them_signs() {
        assert_eq!(super::signs_with_another("bob", Some("bob")), None);
        assert_eq!(
            super::signs_with_another("bob", Some("alice")).as_deref(),
            Some(
                "`alice` stays the active wallet: run `ducktape wallet use bob` to sign with this one"
            )
        );
        assert_eq!(
            super::signs_with_another("bob", None).as_deref(),
            Some("no wallet is active: run `ducktape wallet use bob` to sign with this one")
        );
    }

    #[test]
    fn a_node_that_broke_ends_with_its_reason_and_starts_again_only_if_it_had_got_on() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = super::Workspace::at(dir.path());
        let hold = workspace.hold(super::Holder::Run).unwrap();
        let broke = |again| {
            let full = noded::Error::Address("the disk is full".to_owned());
            let error = Box::new(full);
            let http = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let stopped = super::Stopped::of_node(noded::Error::Broke { again, error }, http);
            super::end_of(&workspace, &hold, Err(stopped)).0
        };
        let node_home::End::Lost { said } = broke(true) else {
            panic!("a node that had got on is started again")
        };
        assert!(said.contains("the disk is full"), "{said}");
        let node_home::End::Failed { said } = broke(false) else {
            panic!("a node that got nowhere stays down with its reason")
        };
        assert!(said.contains("the disk is full"), "{said}");
    }

    #[test]
    fn an_end_the_workspace_cannot_record_still_says_what_ended_the_node() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = super::Workspace::at(dir.path());
        let hold = workspace.hold(super::Holder::Run).unwrap();
        let record = dir.path().join("hold.toml");
        std::fs::remove_file(&record).unwrap();
        std::fs::create_dir(&record).unwrap();
        let broke = super::Stopped::Failed("the disk is full".to_owned());
        assert_eq!(
            super::ended(&workspace, &hold, Err(broke)),
            Err("the disk is full".to_owned())
        );
        let unrecorded = super::ended(&workspace, &hold, Ok(())).unwrap_err();
        assert!(unrecorded.contains("hold.toml"), "{unrecorded}");
    }

    #[test]
    fn a_command_hears_the_nodes_first_failure_and_never_asks_it_again() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = super::Workspace::at(dir.path());
        let logs = abi::encode(&vec!["up".to_owned()]);
        let (base, asked) = answering(vec![(503, Vec::new()), (200, logs)]);
        let client = super::client(&workspace, Some(base)).unwrap();
        let runtime = super::client_runtime().unwrap();
        let failed = runtime.block_on(client.logs()).unwrap_err();
        let busy = matches!(failed, node_client::Error::Failed { status: 503, .. });
        assert!(busy, "{failed}");
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    fn status() -> super::Status {
        super::Status {
            network: "pond".to_owned(),
            time: 1,
            block_time_ms: 1000,
            epoch_length: 64,
            height: 100,
            tip: [1; 32],
            root: abi::Root([2; 32]),
            epoch: 1,
            identity: vec![3; 32],
            contract: 1,
            genesis: [7; 32],
            roles: abi::Roles::default(),
        }
    }

    #[test]
    fn a_protocol_vote_reads_its_history_file_or_composes_it_and_builds_valsets_motions() {
        let voted = |args: &[&str]| {
            let args = ["ducktape", "vote", "protocol", "import"]
                .iter()
                .chain(args);
            let Verb::Vote(VoteVerb::Protocol(vote)) = Cli::try_parse_from(args).unwrap().verb
            else {
                panic!("not a protocol vote");
            };
            vote.motion(&status())
        };
        let import = |requested: u64| {
            serde_json::json!({
                "network": "706f6e64",
                "founding": { "genesis": "07".repeat(32), "epoch_length": 64, "version": 2 },
                "history": {
                    "layout": 0,
                    "reads": 0,
                    "measured_depth": 0,
                    "counted_depth": 0,
                    "renamed": 0,
                    "carrier": 0,
                    "kernel": 0,
                    "follows": 0,
                    "calls_follow": 0,
                    "preparation_responder": null,
                    "read_responder": null,
                },
                "requested": requested,
            })
        };
        let motion =
            |import: serde_json::Value| Ok(serde_json::json!({ "import_protocol": import }));
        assert_eq!(voted(&[]), motion(import(193)));
        assert_eq!(voted(&["--requested", "900"]), motion(import(900)));
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), import(500).to_string()).unwrap();
        assert_eq!(voted(&[file.path().to_str().unwrap()]), motion(import(500)));
        assert_eq!(voted(&[&import(500).to_string()]), motion(import(500)));
        let upgrade = super::ProtocolVote::Upgrade {
            previous_version: 1,
            previous_from: 0,
            next_version: 2,
            next_from: 640,
        };
        assert_eq!(
            upgrade.motion(&status()),
            Ok(serde_json::json!({ "upgrade": {
                "previous": { "version": 1, "from": 0 },
                "next": { "version": 2, "from": 640 },
            } }))
        );
    }

    #[test]
    fn a_vote_vouches_only_for_a_node_that_runs_this_build_and_executes_the_version() {
        let newest = host::protocol::CURRENT;
        let executes = super::this_node_executes;
        assert_eq!(executes(newest, Some("a1"), Some("a1")), Ok(()));
        let older = executes(newest, Some("b2"), Some("a1")).unwrap_err();
        assert!(older.contains("your node runs b2"), "{older}");
        for (node, ours) in [(None, None), (None, Some("a1")), (Some("a1"), None)] {
            let unnamed = executes(newest, node, ours).unwrap_err();
            assert!(unnamed.contains("names no commit"), "{unnamed}");
        }
        assert!(executes(newest + 1, Some("a1"), Some("a1")).is_err());

        let running = abi::version::Version::Running as u64;
        let vote = |previous_version| super::ProtocolVote::Upgrade {
            previous_version,
            previous_from: 0,
            next_version: newest,
            next_from: 640,
        };
        let vouches = |from| vote(from).begins_where_no_node_says_what_it_runs();
        assert_eq!(vouches(running - 1), Some(newest));
        assert_eq!(vouches(running), None);
    }

    #[test]
    fn a_motion_given_as_json_goes_as_said_and_a_role_motion_keeps_the_check_of_its_source() {
        let args = ["ducktape", "vote", "motion", "web.json", "--rollback"];
        let Verb::Vote(vote) = Cli::try_parse_from(args).unwrap().verb else {
            panic!("not a vote");
        };
        assert!(vote.rollback());
        assert!(matches!(
            vote,
            VoteVerb::Motion {
                motion: Some(_),
                ..
            }
        ));
        let web = serde_json::json!({ "web": { "archive": { "sha256": "ab".repeat(32) } } });
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), web.to_string()).unwrap();
        let itself = format!(" {web}");
        for given in [file.path(), std::path::Path::new(&itself)] {
            assert_eq!(super::given_json(Some(given.to_owned())), Ok(web.clone()));
        }
        assert!(super::given_json(Some("{\"web\"".into())).is_err());
        let motion = super::declared(web.clone()).unwrap();
        assert_eq!((motion.json, motion.role), (web, None));
        let role =
            |op: serde_json::Value| serde_json::json!({ "role": { "role": "programs", "op": op } });
        let motion = super::declared(role("043c".into())).unwrap();
        assert_eq!(motion.json, role("043c".into()));
        assert_eq!(motion.role, Some(("programs".to_owned(), vec![4, 60])));
        for unread in [
            serde_json::json!("04g"),
            serde_json::json!({ "utf8": "op" }),
            serde_json::Value::Null,
        ] {
            assert!(super::declared(role(unread)).is_err());
        }
    }

    #[test]
    fn a_vote_that_passed_and_waits_for_a_computer_is_told_from_one_that_wants_votes() {
        let counted = |votes| serde_json::json!({ "votes": votes, "needed": 2 });
        assert_eq!(super::stands(12, &counted(1)), "counted 1 of 2 at block 12");
        assert!(super::stands(12, &counted(2)).starts_with("passed at block 12 with 2 of 2;"));
    }

    #[test]
    fn an_enacted_role_vote_says_what_became_of_its_op_and_fails_where_it_was_refused() {
        let decision = |outcome: serde_json::Value| serde_json::json!({ "decision": { "height": 12, "outcome": outcome } });
        let why =
            serde_json::json!({ "refused": { "code": "not_found", "why": "no such change" } });
        assert_eq!(
            super::became(12, &decision(why)),
            Err(
                "enacted at block 12, and its op was refused: not_found: no such change".to_owned()
            )
        );
        for (outcome, says) in [
            (
                decision("applied".into()),
                "enacted at block 12, and its op applied",
            ),
            (
                decision("sent".into()),
                "enacted at block 12; its op is not answered yet",
            ),
            (
                serde_json::Value::Null,
                "enacted at block 12; valset does not say what became of its op",
            ),
        ] {
            assert_eq!(super::became(12, &outcome), Ok(says.to_owned()));
        }
    }

    #[test]
    fn a_landed_op_answers_its_output_and_a_refused_one_its_refusal_whatever_ran_under_it() {
        let under = vec![receipt("chat", refused(), vec![])];
        assert_eq!(
            super::landed_output(12, receipt("valset", applied(), under)),
            Ok(vec![7])
        );
        assert_eq!(
            super::landed_output(12, receipt("valset", refused(), vec![])),
            Err("refused at block 12: invalid_input: the op does not read".to_owned())
        );
    }

    #[test]
    fn a_registered_halo_address_refuses_a_bind_only_host_and_run_binds_one() {
        let verbs: [&[&str]; 3] = [
            &["init", "founding.toml", "--halo-address"],
            &["run", "--join", "https://a.example.org", "--halo-address"],
            &["halo"],
        ];
        let parsed = |verb: &[&str], halo: &str| {
            let args: Vec<&str> = ["ducktape"]
                .into_iter()
                .chain(verb.iter().copied())
                .chain([halo])
                .collect();
            Cli::try_parse_from(args)
        };
        for verb in verbs {
            for bind_only in [
                "0.0.0.0:9100",
                "[::]:9100",
                "127.0.0.1:9100",
                "localhost:9100",
            ] {
                let refused = parsed(verb, bind_only).err().unwrap().to_string();
                assert!(
                    refused.contains("halo: "),
                    "{verb:?} {bind_only}: {refused}"
                );
            }
            assert!(parsed(verb, "a.example.org:9100").is_ok(), "{verb:?}");
        }
        let run = Cli::try_parse_from([
            "ducktape",
            "run",
            "--listen",
            "127.0.0.1:9000",
            "--halo",
            "0.0.0.0:9100",
        ])
        .unwrap();
        let Verb::Run(args) = run.verb else {
            panic!("run parses");
        };
        assert_eq!(args.halo, Some("0.0.0.0:9100".parse().unwrap()));
    }

    #[test]
    fn a_join_flag_needs_join_and_a_bound_halo_registers_only_a_dialable_host() {
        let joining = run(&["--join", "https://a.example.org", "--halo", "0.0.0.0:9100"]);
        let Verb::Run(args) = joining.unwrap().verb else {
            panic!("run parses");
        };
        assert_eq!(args.join.source.as_deref(), Some("https://a.example.org"));
        assert_eq!(args.join.halo_address, None);
        for unjoined in [
            ["--halo-address", "a.example.org:9100"],
            ["--invite", "00"],
            ["--address", "tcp://a.example.org:9000"],
        ] {
            assert!(run(&unjoined).is_err(), "{unjoined:?}");
        }
        assert_eq!(halo_bound("0.0.0.0:9100".parse().unwrap()), None);
        assert_eq!(
            halo_bound("198.51.100.7:9100".parse().unwrap()),
            Some("198.51.100.7:9100".to_string())
        );
    }

    #[test]
    fn a_join_that_names_no_socket_settles_the_ones_its_node_starts_on() {
        use commonware_cryptography::Signer as _;
        let dir = tempfile::tempdir().unwrap();
        let workspace = super::Workspace::at(dir.path());
        let node = commonware_cryptography::ed25519::PrivateKey::from_seed(2);
        let access = node_seal::reach::Access {
            node: node.public_key().as_ref().try_into().unwrap(),
            chain: "home-1".to_owned(),
            coordinators: Vec::new(),
            sequence: 1,
        };
        let text = super::Pass::inviting(access.sign(&node)).write();
        let unlisted = super::joined_first(
            &workspace,
            vec![super::Source::read(&text).unwrap()],
            super::JoinArgs::default(),
            &Settings::default(),
            |_| {},
        );
        let said = unlisted.unwrap_err();
        assert!(said.contains("no coordinator is listed"), "{said}");
        let started = super::NodeConfig::load(&workspace, Settings::default()).unwrap();
        assert!(started.listen.p2p.at().ip().is_unspecified());
    }

    #[test]
    fn a_join_says_what_it_waits_for_and_once_joined_what_to_do_next() {
        use super::{Ink, Joining, joining_here};
        let plain = Ink { styled: false };
        let said = |stage| joining_here(&plain, &stage, std::path::Path::new("/w/node"));
        let seating = |seconds| Joining::Seating {
            network: "home".to_owned(),
            within: std::time::Duration::from_secs(seconds),
        };
        assert!(said(seating(64)).contains("home gives this computer its seat"));
        assert!(said(seating(64)).contains("within 64 seconds."));
        assert!(said(seating(4096)).contains("within 69 minutes."));
        let joined = said(Joining::Joined {
            network: "home".to_owned(),
            height: 268,
        });
        assert!(joined.contains("✓ This computer has joined home, at block 268."));
        let next = "    ducktape --workspace \"/w/node\" service install\n";
        assert_eq!(joined.contains(next), cfg!(unix), "{joined}");
    }

    #[test]
    fn clearing_the_halo_address_names_no_address() {
        let parsed = Cli::try_parse_from(["ducktape", "clear-halo"]).unwrap();
        assert!(matches!(parsed.verb, Verb::ClearHalo));
        assert!(Cli::try_parse_from(["ducktape", "clear-halo", "a.example.org:9100"]).is_err());
    }

    #[test]
    fn a_text_that_is_no_invite_is_called_none() {
        for text in ["0", "00", "an invite"] {
            let said = super::decode_invite(text).err().unwrap();
            assert!(said.starts_with("that is no invite"), "{said}");
        }
    }

    #[test]
    fn withdraw_invite_reads_the_printed_invite_and_names_its_nonce_for_its_own_issuer_alone() {
        let invite = super::Invite {
            issuer: vec![1; 32],
            grant: super::Grant {
                network: b"loopback".to_vec(),
                nonce: [0xab; 16],
                expires: 9,
            },
            signature: vec![2; 64],
        };
        let printed = hex::encode(abi::encode(&invite));
        let parsed = Cli::try_parse_from(["ducktape", "withdraw-invite", &printed]).unwrap();
        let Verb::WithdrawInvite { invite: read } = parsed.verb else {
            panic!("not a withdrawal");
        };
        assert_eq!(read, invite);
        let named = serde_json::json!({ "withdraw_invite": { "nonce": "ab".repeat(16) } });
        assert_eq!(withdrawal(&read, &[1; 32]), Ok(named));
        assert!(
            withdrawal(&read, &[3; 32])
                .unwrap_err()
                .contains("only that node")
        );
        assert!(Cli::try_parse_from(["ducktape", "withdraw-invite", "0a0b"]).is_err());
        assert!(Cli::try_parse_from(["ducktape", "withdraw-invite"]).is_err());
    }

    #[test]
    fn decode_reads_a_programs_op_bytes_given_as_hex() {
        let parsed = Cli::try_parse_from(["ducktape", "decode", "identity", "0a0b"]).unwrap();
        let Verb::Decode { program, hex } = parsed.verb else {
            panic!("not a decode");
        };
        assert_eq!(
            (program.as_str(), op_bytes(&hex)),
            ("identity", Ok(vec![10, 11]))
        );
        assert!(op_bytes("not hex").is_err());
        assert!(Cli::try_parse_from(["ducktape", "decode", "identity"]).is_err());
    }

    #[test]
    fn schema_is_asked_of_every_program_or_of_one_part_of_one() {
        let schema = |args: &[&str]| {
            let all = ["ducktape", "schema"].into_iter();
            Cli::try_parse_from(all.chain(args.iter().copied())).map(|_| ())
        };
        assert!(schema(&[]).is_ok());
        assert!(schema(&["identity"]).is_ok());
        assert!(schema(&["identity", "--op", "create"]).is_ok());
        assert!(schema(&["identity", "--heading", "## Keys"]).is_ok());
        assert!(schema(&["--op", "create"]).is_err());
        assert!(schema(&["identity", "--op", "create", "--query", "get"]).is_err());
        assert!(schema(&["identity", "--whole", "--guide"]).is_err());
    }

    #[test]
    fn a_query_is_json_unless_it_says_raw_and_then_its_bytes_come_from_a_file_or_stdin() {
        let query = |args: &[&str]| {
            let all = ["ducktape", "query", "files"].into_iter();
            let parsed = Cli::try_parse_from(all.chain(args.iter().copied()))?;
            let Verb::Query { query, raw, .. } = parsed.verb else {
                panic!("not a query");
            };
            Ok::<_, clap::Error>((query, raw))
        };
        assert_eq!(
            query(&["\"Head\""]).unwrap(),
            (Some("\"Head\"".into()), None)
        );
        assert_eq!(query(&["--raw"]).unwrap(), (None, Some(None)));
        assert_eq!(
            query(&["--raw", "q.bin"]).unwrap(),
            (None, Some(Some("q.bin".into())))
        );
        assert!(query(&[]).is_err());
        assert!(query(&["\"Head\"", "--raw"]).is_err());
    }

    #[test]
    fn a_programs_schedule_over_from_flags_is_the_set_as_programs_reads_it_and_none_expects_a_free_name()
     {
        let op = |expected: &str, params: &str| {
            let parsed = Cli::try_parse_from([
                "ducktape",
                "vote",
                "programs",
                "schedule-over",
                "--program",
                "identity",
                "--code",
                "sha256:d7b70d38569bb0358681a14b5b7e9c24e38a4492e3ab3c1ccb1108fcb9b1370c",
                "--expected",
                expected,
                "--at",
                "438500",
                "--params",
                params,
            ])
            .unwrap();
            let Verb::Vote(VoteVerb::Programs(ProgramsVote::ScheduleOver { set, .. })) =
                parsed.verb
            else {
                panic!("not a programs schedule-over");
            };
            set.op()
        };
        let live = "sha256:1e4d25ba830def4c9f5ef690d4dfed9b6994c9ced476fae329b7e40ea762f9fd";
        assert_eq!(
            op(live, "").unwrap(),
            serde_json::json!({"schedule_over": {
                "scheduled": {"height": 438500, "change": {"set": {
                    "program": "identity",
                    "code": {"sha256": "d7b70d38569bb0358681a14b5b7e9c24e38a4492e3ab3c1ccb1108fcb9b1370c"},
                    "params": "",
                }}},
                "expected": {"sha256": "1e4d25ba830def4c9f5ef690d4dfed9b6994c9ced476fae329b7e40ea762f9fd"},
            }})
        );
        let fresh = op("none", "").unwrap();
        assert_eq!(fresh["schedule_over"]["expected"], serde_json::Value::Null);
        assert!(op(&live["sha256:".len()..], "").is_err());
        let carried = op(live, "0AFF").unwrap();
        assert_eq!(
            carried["schedule_over"]["scheduled"]["change"]["set"]["params"],
            "0aff"
        );
        assert!(op(live, "0g").is_err());
        let code = super::blob_id(live).unwrap();
        assert_eq!(super::blob_of(&super::blob_json(&code)), Some(code));
    }

    #[test]
    fn a_wallet_takes_no_words_as_an_argument_and_restores_under_a_named_scheme() {
        let read = |args: &[&str]| {
            let asked = ["ducktape", "wallet"]
                .into_iter()
                .chain(args.iter().copied());
            Cli::try_parse_from(asked).map(|cli| cli.verb)
        };
        let words = "abandon ability able";
        assert!(read(&["import", "alice", words]).is_err());
        assert!(read(&["import", "alice", "--scheme", "ed25519", words]).is_err());
        assert!(read(&["import", "alice"]).is_err());
        for kind in keystore::Kind::ALL {
            let named = kind.to_string();
            let Ok(Verb::Wallet(WalletVerb::Import { scheme, .. })) =
                read(&["import", "alice", "--scheme", &named])
            else {
                panic!("not an import");
            };
            assert_eq!(scheme, kind);
        }
        let Ok(Verb::Wallet(WalletVerb::New { scheme, .. })) = read(&["new", "alice"]) else {
            panic!("not a new wallet");
        };
        assert_eq!(scheme, keystore::Kind::MlDsa65);
    }

    #[test]
    fn a_value_to_seal_is_no_argument_and_an_opened_one_goes_one_way() {
        let takes = |args: &[&str]| {
            let asked = ["ducktape"].into_iter().chain(args.iter().copied());
            Cli::try_parse_from(asked).is_ok()
        };
        assert!(takes(&["seal", "model", "0c6f"]));
        assert!(takes(&["seal", "model", "0c6f", "15/key"]));
        assert!(!takes(&["seal", "model", "0c6f", "15/key", "token"]));
        assert!(takes(&["open", "0c6f", "--to", "token"]));
        assert!(!takes(&["open", "0c6f", "--show", "--to", "token"]));
    }

    #[test]
    fn a_consent_never_expires_and_is_for_the_active_key_unless_told() {
        let parsed = Cli::try_parse_from(["ducktape", "wallet", "consent", "--account", "18"]);
        let Verb::Wallet(WalletVerb::Consent {
            account,
            key,
            scheme,
            network,
            expires,
            node_key,
        }) = parsed.unwrap().verb
        else {
            panic!("not a consent");
        };
        assert_eq!(
            (account, key, network, expires, node_key),
            (18, None, None, None, false)
        );
        assert_eq!(scheme, None);
        let passkey = [
            "ducktape",
            "wallet",
            "consent",
            "--account",
            "18",
            "--scheme",
            "secp256r1",
        ];
        assert!(Cli::try_parse_from(passkey).is_ok());
        let mldsa = [
            "ducktape",
            "wallet",
            "consent",
            "--account",
            "18",
            "--scheme",
            "ml_dsa65",
        ];
        let Verb::Wallet(WalletVerb::Consent { scheme, .. }) =
            Cli::try_parse_from(mldsa).unwrap().verb
        else {
            panic!("not a consent");
        };
        assert_eq!(scheme, Some(keyscheme::KeyScheme::MlDsa65));
        let slhdsa = [
            "ducktape",
            "wallet",
            "consent",
            "--account",
            "18",
            "--scheme",
            "slh_dsa_sha2_192s",
        ];
        let Verb::Wallet(WalletVerb::Consent { scheme, .. }) =
            Cli::try_parse_from(slhdsa).unwrap().verb
        else {
            panic!("not a consent");
        };
        assert_eq!(scheme, Some(keyscheme::KeyScheme::SlhDsaSha2_192s));
        let unknown = [
            "ducktape",
            "wallet",
            "consent",
            "--account",
            "18",
            "--scheme",
            "bls12381",
        ];
        assert!(Cli::try_parse_from(unknown).is_err());
        let by_node = [
            "ducktape",
            "wallet",
            "consent",
            "--account",
            "75",
            "--node-key",
        ];
        let Verb::Wallet(WalletVerb::Consent { node_key, .. }) =
            Cli::try_parse_from(by_node).unwrap().verb
        else {
            panic!("not a consent");
        };
        assert!(node_key);
    }

    fn run(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(["ducktape", "run"].into_iter().chain(args.iter().copied()))
    }

    fn run_settings(args: &[&str]) -> Settings {
        let Verb::Run(run) = run(args).unwrap().verb else {
            panic!("not a run");
        };
        run.settings()
    }

    fn count(count: usize) -> NonZeroUsize {
        NonZeroUsize::new(count).unwrap()
    }

    #[test]
    fn a_count_flag_refuses_zero_and_past_a_tokio_semaphore() {
        let past_tokio = (tokio::sync::Semaphore::MAX_PERMITS + 1).to_string();
        for flag in [
            "--halo-inbound-streams",
            "--halo-datagrams",
            "--blob-serves-in-flight",
            "--blob-backlog",
            "--live-session-inbound",
            "--live-session-outbound",
            "--live-group-queue",
            "--live-peer-queue",
            "--live-lane-per-sender",
            "--asks-at-once",
        ] {
            assert!(run(&[flag, "0"]).is_err(), "{flag}");
            assert!(run(&[flag, &past_tokio]).is_err(), "{flag}");
            assert!(run(&[flag, "1"]).is_ok(), "{flag}");
        }
        assert!(run(&["--blob-gatherers", "0"]).is_err());
        assert!(
            run(&["--live-linger-ms", "0"]).is_err(),
            "a live clock runs"
        );
    }

    #[test]
    fn a_flag_not_given_leaves_its_setting_to_the_file() {
        assert_eq!(run_settings(&[]), Settings::default());
    }

    #[test]
    fn every_run_flag_reaches_its_setting() {
        let settings = run_settings(&[
            "--listen",
            "127.0.0.1:9000",
            "--http",
            "127.0.0.1:8844",
            "--tls",
            "127.0.0.1:9443",
            "--halo",
            "0.0.0.0:9100",
            "--live",
            "0.0.0.0:9200",
            "--log",
            "debug",
            "--halo-egress",
            "1000000",
            "--halo-inbound-streams",
            "32",
            "--halo-datagrams",
            "128",
            "--blob-serves-in-flight",
            "3",
            "--blob-backlog",
            "40",
            "--blob-gatherers",
            "5",
            "--live-session-inbound",
            "64",
            "--live-session-outbound",
            "256",
            "--live-group-queue",
            "8",
            "--live-peer-queue",
            "32",
            "--live-lane-per-sender",
            "16",
            "--live-linger-ms",
            "700",
            "--asks-at-once",
            "6",
            "--query-fuel",
            "5000000",
            "--leader-timeout-ms",
            "4000",
            "--certification-timeout-ms",
            "6000",
            "--timeout-retry-ms",
            "2000",
            "--block-cpus",
            "0-5",
            "--artifact-origin",
            "https://artifact.example.org",
            "--artifact-page",
            "https://example.org",
            "--artifact-page",
            "https://pond.example.org",
        ]);
        assert_eq!(
            settings,
            Settings {
                listen: Some(Place::Only("127.0.0.1:9000".parse().unwrap())),
                http: Some(Place::Only("127.0.0.1:8844".parse().unwrap())),
                tls: Some("127.0.0.1:9443".parse().unwrap()),
                halo: Some(Place::Only("0.0.0.0:9100".parse().unwrap())),
                live: Some("0.0.0.0:9200".parse().unwrap()),
                picked: Vec::new(),
                log: Some("debug".into()),
                block_cpus: Some(CpuList::parse("0-5").unwrap()),
                own_halo: None,
                router_port: None,
                follow_core: None,
                halo_owner: None,
                load: LoadSettings {
                    halo_egress: Some(1_000_000),
                    halo_inbound_streams: Some(count(32)),
                    halo_datagrams: Some(count(128)),
                    blob_serves_in_flight: Some(count(3)),
                    blob_backlog: Some(count(40)),
                    blob_gatherers: Some(count(5)),
                    live_session_inbound: Some(count(64)),
                    live_session_outbound: Some(count(256)),
                    live_group_queue: Some(count(8)),
                    live_peer_queue: Some(count(32)),
                    live_lane_per_sender: Some(count(16)),
                    live_linger_ms: NonZeroU64::new(700),
                    asks_at_once: Some(count(6)),
                    query_fuel: NonZeroU64::new(5_000_000),
                    proven_closes: None,
                    keep_blocks_days: None,
                },
                consensus: ConsensusSettings {
                    leader_timeout_ms: Some(4000),
                    certification_timeout_ms: Some(6000),
                    timeout_retry_ms: Some(2000),
                },
                light: None,
                artifact: ArtifactSettings {
                    origin: Some("https://artifact.example.org".into()),
                    pages: vec![
                        "https://example.org".into(),
                        "https://pond.example.org".into()
                    ],
                },
                unread: Vec::new(),
            }
        );
    }
}
