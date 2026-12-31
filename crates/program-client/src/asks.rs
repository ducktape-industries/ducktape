//! What a command, a node or a halo asks by name of the program in a role, each written once: the JSON it sends, what
//! it reads of the answer, and whether it goes on where a program does not take it. Whoever asks writes its JSON here,
//! and `all` is the same as data, which a program that is to fill a role is held to by the interface its code carries.
use std::fmt;

use abi::protocol::History;
use abi::role;
use abi::version::Version;
use borsh::schema::Declaration;
use borsh_json::{Fault, Interface, declared_at, spelled};
use serde::Serialize;
use serde_json::{Value, json};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Op,
    Query,
}

/// What becomes of whoever asks where the program does not take what is asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Without {
    Fails,
    /// It has another way, or does without. What only a program from before a newer ask is asked is one of these.
    GoesOn,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ask {
    /// The role whose program is asked, or the id of the program where it is asked by that.
    pub of: &'static str,
    pub side: Side,
    /// The JSON, a text that opens with `$` where the asker's own value stands.
    pub said: Value,
    /// The parts of the reply that are read, or of what the op returns, as [`declared_at`] names them.
    pub reads: Vec<String>,
    pub without: Without,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Unmet {
    Untaken(Fault),
    /// The program takes it, and answers it without a part that is read.
    Unread(Fault),
}

impl fmt::Display for Unmet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unmet::Untaken(fault) => write!(f, "the program does not take it: {fault}"),
            Unmet::Unread(fault) => write!(f, "the answer lacks what is read of it: {fault}"),
        }
    }
}

impl Ask {
    pub fn taken_by(&self, program: &Interface) -> Result<(), Unmet> {
        let taken = match self.side {
            Side::Op => program.op_fits(&self.said, is_hole),
            Side::Query => program.query_fits(&self.said, is_hole),
        };
        taken.map_err(Unmet::Untaken)?;
        let mut parts = self.reads.iter();
        let unread = parts.find_map(|part| self.answered(program, part).err());
        unread.map_or(Ok(()), |fault| Err(Unmet::Unread(fault)))
    }

    fn answered(&self, program: &Interface, part: &str) -> Result<Declaration, Fault> {
        if self.side == Side::Query {
            return program.reply_at(part);
        }
        let mut returns = program.returns.iter().flatten();
        let returned = returns.find(|(op, _)| spelled(op) == self.name());
        let (_, of) = returned.ok_or_else(|| Fault::Undefined {
            declaration: format!("what {} returns", self.name()),
        })?;
        declared_at(&program.schema, of, "returned", part)
    }

    /// The op or query it is, as the JSON names it.
    pub fn name(&self) -> &str {
        match &self.said {
            Value::Object(named) => named.keys().next().map_or("", String::as_str),
            said => said.as_str().unwrap_or_default(),
        }
    }
}

fn is_hole(value: &Value) -> bool {
    value.as_str().is_some_and(|text| text.starts_with('$'))
}

/// A key's own word that it goes onto an account.
pub fn consent(
    key: impl Serialize,
    account: impl Serialize,
    expires_at: impl Serialize,
    proof: impl Serialize,
) -> Value {
    json!({ "key": key, "account": account, "expires_at": expires_at, "proof": proof })
}

/// One file of a core that a vote adopts.
pub fn core_binary(blob: impl Serialize, len: impl Serialize) -> Value {
    json!({ "blob": blob, "len": len })
}

/// The core that a vote adopts, for one platform.
pub fn core_platform(name: impl Serialize, node: impl Serialize, halo: impl Serialize) -> Value {
    json!({ "name": name, "node": node, "halo": halo })
}

/// One thing beside its commit that a core was built from.
pub fn core_input(name: impl Serialize, value: impl Serialize) -> Value {
    json!({ "name": name, "value": value })
}

const FIRST: History = History::FROM_THE_FIRST_BLOCK;

macro_rules! example {
    ($hole:ident) => {
        concat!("$", stringify!($hole))
    };
    ($hole:ident $like:expr) => {
        $like
    };
}

macro_rules! asks {
    ($(
        $module:ident of $of:expr => {$(
            $(#[$doc:meta])*
            $side:ident $name:ident($($hole:ident $(like $like:expr)?),*) = $said:tt,
                reads [$($part:literal),*], without $without:ident;
        )*}
    )*) => {
        $(pub mod $module {
            use super::*;

            pub const OF: &str = $of;

            $(
                $(#[$doc])*
                pub fn $name($($hole: impl Serialize),*) -> Value {
                    json!($said)
                }
            )*

            pub fn all() -> Vec<Ask> {
                vec![$(Ask {
                    of: OF,
                    side: Side::$side,
                    said: $name($(example!($hole $($like)?)),*),
                    reads: vec![$($part.to_owned()),*],
                    without: Without::$without,
                }),*]
            }
        })*

        /// Every ask, git's of forge among them.
        pub fn all() -> Vec<Ask> {
            [$($module::all(),)* crate::forge::asks::all()].concat()
        }
    };
}

asks! {
    identity of role::IDENTITY => {
        /// The account a key acts as.
        Query of_key(key) = { "of_key": { "key": key } },
            reads ["number"], without Fails;
        /// The account a key acts as or reads by.
        Query reads_as(key) = { "reads_as": { "key": key } },
            reads ["number"], without Fails;
        Query generation(key) = { "generation": { "key": key } },
            reads ["generation"], without Fails;
        Query profile(number) = { "profile": { "number": number } },
            reads ["profile.number", "profile.name", "profile.kind.program.manager"], without Fails;
        Query asking(place) = { "asking": { "place": place } },
            reads [
                "asking.request", "asking.key", "asking.scheme", "asking.hello", "asking.answered", "asking.takes"
            ], without Fails;
        /// One answer to a request, the first from `nth` on.
        Query asking_answer(request, nth) =
            { "asking_answers": { "request": request, "from": nth, "limit": 1 } },
            reads ["asking_answers.0.hello", "asking_answers.0.sealed"], without Fails;
        /// What a key somebody was handed in a link opens now, by a program that has such keys.
        Query opens(key) = { "opens": { "key": key } },
            reads ["opens.program"], without GoesOn;
        Query node_invite(key) = { "node_invite": { "key": key } },
            reads ["node_invite.owner"], without Fails;
        /// Whose an invite is, of a program from before invites were made for a computer.
        Query invited_by(key) = { "invite": { "key": key } },
            reads ["number"], without GoesOn;
        Op create(name, scheme) = { "create": { "name": name, "scheme": scheme } },
            reads [], without Fails;
        Op create_invited(name, scheme, invite, proof) =
            { "create_invited": { "name": name, "scheme": scheme, "invite": invite, "proof": proof } },
            reads [], without Fails;
        /// `consent` is what [`super::consent`] writes.
        Op add_key(scheme, label, consent like consent("$key", "$account", "$expires_at", "$proof")) =
            { "add_key": { "scheme": scheme, "label": label, "consent": consent } },
            reads [], without Fails;
        Op remove_key(account, key) = { "remove_key": { "account": account, "key": key } },
            reads [], without Fails;
        Op ask_to_join(scheme, hello) = { "ask_to_join": { "scheme": scheme, "hello": hello } },
            reads ["request", "place"], without Fails;
        Op answer_asking(request, hello, sealed) =
            { "answer_asking": { "request": request, "hello": hello, "sealed": sealed } },
            reads [], without Fails;
        Op stop_asking(request) = { "stop_asking": { "request": request } },
            reads [], without GoesOn;
        Op invite(key) = { "invite": { "key": key } },
            reads [], without Fails;
        Op invite_node(key, owner) = { "invite_node": { "key": key, "owner": owner } },
            reads ["join"], without Fails;
    }

    programs of role::PROGRAMS => {
        /// Each name a program went by before the one it has, up to a block.
        Query renames(height) = { "renames": height },
            reads ["renames.0.0", "renames.0.1"], without Fails;
        Op schedule_over(height, program, code, params, expected) =
            { "schedule_over": {
                "scheduled": {
                    "height": height,
                    "change": { "set": { "program": program, "code": code, "params": params } },
                },
                "expected": expected,
            } },
            reads [], without Fails;
    }

    halo of role::HALO => {
        /// The computer's other key, where the network holds the two as one computer's.
        Query beside(key) = { "beside": { "key": key } },
            reads ["beside"], without GoesOn;
        /// That the sender and `key` are of one computer.
        Op stands_beside(key) = { "beside": { "key": key } },
            reads [], without GoesOn;
        Op take_out(node) = { "take_out": { "node": node } },
            reads [], without Fails;
        /// The computer off the list, by a program from before `take_out`.
        Op leave() = "leave",
            reads [], without GoesOn;
        Op lacks(grants like [["$grant", "$why"]]) = { "lacks": { "grants": grants } },
            reads [], without GoesOn;
        Op lends(cpu, memory, disk) =
            { "lends": { "most": { "cpu": cpu, "memory": memory, "disk": disk } } },
            reads [], without GoesOn;
        Op register_invited(name, invite, proof) =
            { "register_invited": { "name": name, "invite": invite, "proof": proof } },
            reads [], without Fails;
        /// What a computer finds of a log it is asked for, `{ "ok": <LogLines> }`, or why it finds nothing,
        /// `{ "err": <why> }`.
        Op log_read(ask, read like json!({ "ok": { "text": "$text", "older": "$older" } })) =
            { "log_read": { "ask": ask, "read": read } },
            reads [], without GoesOn;
    }

    validators of role::VALIDATORS => {
        /// A vote for a motion, whichever.
        Op vote(motion) = { "vote": motion },
            reads ["enacted", "counted.votes", "counted.needed"], without Fails;
        Op promote(key) = { "vote": { "promote": { "key": key } } },
            reads [], without Fails;
        Op demote(key) = { "vote": { "demote": { "key": key } } },
            reads [], without Fails;
        Op remove(key) = { "vote": { "remove": { "key": key } } },
            reads [], without Fails;
        Op door(open) = { "vote": { "door": { "open": open } } },
            reads [], without Fails;
        /// An op of the program in a role, sent as the validators' once it passes.
        Op role(role, op) = { "vote": { "role": { "role": role, "op": op } } },
            reads [], without Fails;
        Op queries(policy) = { "vote": { "queries": { "policy": policy } } },
            reads [], without Fails;
        Op import_protocol(import) = { "vote": { "import_protocol": import } },
            reads [], without Fails;
        /// The import of a network that began on the rules of the first version.
        Op import_first_protocol(network, genesis, epoch_length, requested) =
            { "vote": { "import_protocol": {
                "network": network,
                "founding": {
                    "genesis": genesis,
                    "epoch_length": epoch_length,
                    "version": (Version::First as u64),
                },
                "history": {
                    "layout": (FIRST.layout),
                    "reads": (FIRST.reads),
                    "measured_depth": (FIRST.measured_depth),
                    "counted_depth": (FIRST.counted_depth),
                    "renamed": (FIRST.renamed),
                    "carrier": (FIRST.carrier),
                    "kernel": (FIRST.kernel),
                    "follows": (FIRST.follows),
                    "calls_follow": (FIRST.calls_follow),
                    "preparation_responder": null,
                    "read_responder": null,
                },
                "requested": requested,
            } } },
            reads [], without Fails;
        Op upgrade(previous_version, previous_from, next_version, next_from) =
            { "vote": { "upgrade": {
                "previous": { "version": previous_version, "from": previous_from },
                "next": { "version": next_version, "from": next_from },
            } } },
            reads [], without Fails;
        /// `upgrade` with the voter's word that its own node executes the next version.
        Op upgrade_vouched(previous_version, previous_from, next_version, next_from) =
            { "vote": { "upgrade_vouched": {
                "previous": { "version": previous_version, "from": previous_from },
                "next": { "version": next_version, "from": next_from },
            } } },
            reads [], without GoesOn;
        /// The network's move to another core: `platforms` as [`super::core_platform`] writes each, `inputs` as
        /// [`super::core_input`] does.
        Op core_update(
            previous,
            platforms like [core_platform("$name", core_binary("$blob", "$len"), core_binary("$blob", "$len"))],
            repository,
            commit,
            inputs like [core_input("$name", "$value")],
            executes
        ) =
            { "vote": { "core_update": {
                "previous": previous,
                "platforms": platforms,
                "source": {
                    "repository": repository,
                    "commit": commit,
                    "inputs": inputs,
                    "executes": executes,
                },
            } } },
            reads [], without Fails;
        Op set_halo(halo) = { "set_halo": { "halo": halo } },
            reads [], without Fails;
        Op clear_halo() = "clear_halo",
            reads [], without Fails;
        /// The computer's seat given up, on a network whose halo program is from before `take_out`.
        Op leave() = "leave",
            reads [], without GoesOn;
        Op withdraw_invite(nonce) = { "withdraw_invite": { "nonce": nonce } },
            reads [], without Fails;
        /// What became of a motion that passed.
        Query decision(motion) = { "decision": { "motion": motion } },
            reads [
                "decision.outcome.applied", "decision.outcome.sent", "decision.outcome.refused.code",
                "decision.outcome.refused.why"
            ], without GoesOn;
        Query waiting(after, limit) = { "waiting": { "page": { "after": after, "limit": limit } } },
            reads [
                "waiting.page.items.0.motion.core_update.platforms.0.name",
                "waiting.page.items.0.motion.core_update.platforms.0.node.blob",
                "waiting.page.items.0.motion.core_update.platforms.0.halo.blob",
                "waiting.page.items.0.motion.core_update.source", "waiting.page.items.0.voters", "waiting.page.next"
            ], without GoesOn;
        Query turns() = "turns",
            reads ["turns.version", "turns.source"], without GoesOn;
        /// The protocol a block runs by, of a program from before `turns`.
        Query protocol_at(height) = { "protocol_at": { "height": height } },
            reads ["protocol_at.version"], without GoesOn;
        /// The core the network adopted for a protocol version.
        Query core(version) = { "core": { "version": version } },
            reads ["core.platforms.0.name", "core.platforms.0.node.blob", "core.platforms.0.halo.blob"],
            without GoesOn;
        /// How many motions passed.
        Query decisions() = "decisions",
            reads ["decisions"], without Fails;
    }

    blobs of role::BLOBS => {
        Op release(from, to, kind) = { "release": { "from": from, "to": to, "kind": kind } },
            reads [], without GoesOn;
    }

    forge of role::FORGE => {
        /// Whether one commit of a repository descends from another.
        Query compare(repo, from, into) =
            { "compare": { "repo": repo, "from": { "oid": from }, "into": { "oid": into } } },
            reads ["compare.comparison.from", "compare.comparison.into", "compare.comparison.base"], without Fails;
    }

    files of "ducktape-industries/files" => {
        Query head() = "head",
            reads ["head.id"], without Fails;
        Query read(path, at, offset, len) =
            { "read": { "path": path, "at": at, "offset": offset, "len": len } },
            reads ["contents.bytes", "contents.snapshot", "contents.size", "contents.offset", "contents.eof"],
            without Fails;
        Query stat(path, at) = { "stat": { "path": path, "at": at } },
            reads ["stat.entry.node.file.exec", "stat.entry.meta"], without Fails;
        /// One file put whole, its `size` bytes in `chunks` already on the network.
        Op commit(base, message, path, exec, meta, size, chunks like ["$chunk"]) =
            { "commit": {
                "base": base,
                "message": message,
                "changes": [{ "put": {
                    "path": path,
                    "exec": exec,
                    "meta": meta,
                    "content": { "chunks": { "size": size, "chunks": chunks } },
                } }],
            } },
            reads [""], without Fails;
    }
}
