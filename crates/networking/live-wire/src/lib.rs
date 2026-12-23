//! The live wire: what a desktop client and a node say to each other over QUIC or a websocket
//! to publish and subscribe to tracks off consensus, and what two nodes say over halo's live lane
//! to carry a track between them. Every message is borsh, read here by one function per message so
//! that no reader ends on a kind added after it; a client depends on this crate alone.

use std::time::Duration;

pub use abi::AccountNumber as Account;
pub use abi::Scheme;
use borsh::{BorshDeserialize, BorshSerialize};

/// The QUIC ALPN a client dials the node's live socket (`run --live`) with.
pub const ALPN: &[u8] = b"ducktape-live";
/// The websocket route a client falls back to on the node's http port.
pub const ROUTE: &str = "/v1/live";
/// GET: borsh `Option<u16>`, the UDP port a client dials for live tracks at the host of its
/// `/v1` url, `None` when the node opened no QUIC door (the websocket alone).
pub const PORT_ROUTE: &str = "/v1/live/port";
/// The signing domain of a session's proof.
pub const NAMESPACE: &[u8] = b"ducktape:live";
/// The signing domain of a linked network's validator's word that it carries a user of its.
pub const CARRIED_NAMESPACE: &[u8] = b"ducktape:live:carried";

/// One object on a group stream.
pub const MAX_STREAM_OBJECT: usize = 64 << 10;
/// A request's cap: a namespace, a track name and the fixed fields fit in it.
pub const CONTROL_BYTES: u32 = 1 << 10;
/// One websocket message's cap: a slice of a group (one or more objects) or a control message,
/// with its framing.
pub const WS_MESSAGE: usize = MAX_STREAM_OBJECT + CONTROL_BYTES as usize;
/// A [`Forward`]'s cap: one that shows a [`Speaker`] carries a key and a signature of any
/// scheme, as the handshake's `Hello` and `Proof` do.
pub const FORWARD_BYTES: u32 = WS_MESSAGE as u32;
/// The most a group may be, the sum of its objects: a wire invariant, the group a publisher
/// encodes and every node refuses alike. The cache keeps one group per track, so it is also the
/// most the cache holds per track, as node memory; a cache budget of its own would be a second
/// symbol, and this wire bound would stay.
pub const MAX_GROUP_BYTES: usize = 4 << 20;
/// A datagram's payload: with its header it fits the path's datagram size (~1200 bytes).
pub const MAX_DATAGRAM_OBJECT: usize = 1100;
pub use abi::live::{MAX_NAMESPACE, MAX_TRACK_NAME};
/// A connection's keep-alive and idle limit, QUIC transport and websocket alike: a client that
/// is silent for `IDLE` is closed, so it pings every `KEEP_ALIVE`, and reads the node the same
/// way.
pub const KEEP_ALIVE: Duration = Duration::from_secs(10);
pub const IDLE: Duration = Duration::from_secs(30);

/// What a message reads as in a build that may be older than the one that wrote it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Heard<T> {
    Known(T),
    /// A message of a kind added after this build, by its tag. Every kind added leads with the
    /// request it is about, 0 for none, so a reader that has no name for it can still say whose
    /// request it can't take.
    Later {
        kind: u8,
        request: RequestId,
    },
}

fn heard<T: BorshDeserialize>(bytes: &[u8], kinds: u8) -> Option<Heard<T>> {
    let (&kind, rest) = bytes.split_first()?;
    if kind < kinds {
        return abi::open::read(bytes).map(Heard::Known);
    }
    let request = abi::open::read(rest).unwrap_or_default();
    Some(Heard::Later { kind, request })
}

/// The default priority of a track, MoQ's: 0 is the highest.
pub const DEFAULT_PRIORITY: Priority = 128;

/// A full track name. `namespace` is stamped by the host, never by the view: `<chain>/<program>/
/// <room>` where `<chain>` is the session's chain id (`<network>#<salt>`), `<program>` the view's
/// program from its manifest and `<room>` the string the view gave. `name` is the view's.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, BorshSerialize, BorshDeserialize)]
pub struct Track {
    pub namespace: String,
    pub name: String,
}

abi::words! {
    /// How a track's objects travel, chosen by the publisher at `Publish` and fixed for its life.
    pub enum Mode {
        /// One QUIC stream per group; objects ordered and reliable within the group; a group may
        /// be cut short (reset) by the publisher when a newer one starts. Cached: the latest group.
        Stream = 0,
        /// Each object its own datagram: unordered, unreliable, the latest wins. Cached: the
        /// latest object of the latest group only.
        Datagram = 1,
    }
}

/// A publisher's priority for a track, 0 the highest. The node sets each of a client's group
/// streams to the track's priority, so the transport serves a higher-priority track's groups
/// first.
pub type Priority = u8;

/// A client-chosen id for a request that lives: a subscription, a published track, a watch.
/// 0 is the handshake's and no request's.
pub type RequestId = u64;
/// A node-chosen short id for a track in data headers.
pub type Alias = u32;

/// A subscriber of the asking node's, as that node tells its own apart.
pub type ListenerId = u64;

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Hello {
    /// The digest of the genesis block of the network the client means.
    pub chain: [u8; 32],
    /// The seated key's scheme, by name: the node verifies the proof under it.
    pub scheme: Scheme,
    /// The seated key, the one the client signs frames with.
    pub key: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Challenge {
    pub nonce: [u8; 32],
}

/// The seated key's signature under [`NAMESPACE`] over [`proof_preimage`].
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Proof {
    pub signature: Vec<u8>,
}

/// What a proof signs, back to back: the chain, the node key the client pinned (the QUIC peer
/// key, or the key `/v1/status` names for a websocket), the nonce and the client's key. The node
/// checks it against its own key, so a proof made for one node is no proof to another.
pub fn proof_preimage(chain: &[u8; 32], node: &[u8], nonce: &[u8; 32], key: &[u8]) -> Vec<u8> {
    [chain.as_slice(), node, nonce.as_slice(), key].concat()
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Welcome {
    /// The account the identity role answers for the session's key.
    pub account: Account,
    /// Whether the path carries datagrams; over a websocket every datagram-mode track degrades
    /// to latest-wins in the node.
    pub datagrams: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Control {
    Hello(Hello),
    Challenge(Challenge),
    Proof(Proof),
    Welcome(Welcome),

    /// Publish `track`; the node answers `Published` with the alias data headers use, or
    /// `Refused`.
    Publish {
        request: RequestId,
        track: Track,
        mode: Mode,
        priority: Priority,
    },
    /// End the track: subscribers hear `Ended { TrackEnded }`, the cache drops.
    Unpublish {
        request: RequestId,
    },
    /// Subscribe; `from` says where to start.
    Subscribe {
        request: RequestId,
        track: Track,
        from: Start,
    },
    Unsubscribe {
        request: RequestId,
    },
    /// Watch a namespace: `Announce` for every track published now and later.
    Watch {
        request: RequestId,
        namespace: String,
    },
    Unwatch {
        request: RequestId,
    },

    Published {
        request: RequestId,
        alias: Alias,
    },
    /// `alias` names the track in data headers; `by` is the account that publishes it; `latest`
    /// is the cached group sent first for a `Latest` subscriber, and `None` for a `Next` one,
    /// which hears only groups that begin after it subscribed. Said again of a subscription that
    /// goes on once its publisher published the track anew, with the alias the new publication's
    /// groups come under, counted from their own start: a subscriber lets go of what it held of
    /// the old ones, and drops what still comes under the old alias.
    Subscribed {
        request: RequestId,
        alias: Alias,
        by: Account,
        mode: Mode,
        latest: Option<u64>,
    },
    /// The number of subscribers of a published track moved, every node counted.
    Subscribers {
        request: RequestId,
        count: u32,
    },
    /// The watch is on: said once, before the `Announce` of every track up now, so a watch of a
    /// namespace with nothing up is answered too.
    Watching {
        request: RequestId,
    },
    /// A track appeared or went away in a watched namespace.
    Announce {
        request: RequestId,
        track: Track,
        by: Account,
        mode: Mode,
        up: bool,
    },
    /// A request ended on the node's side.
    Ended {
        request: RequestId,
        reason: End,
    },
    /// A request was refused, or an object was dropped for a reason the client sees once.
    Refused {
        request: RequestId,
        code: Code,
    },
    /// The request waits: the node holds it, whole, for want of a grant (`code` is
    /// `NotGranted`), and answers it as asked on the block whose grant covers it. Said once;
    /// `Unpublish`, `Unsubscribe` or `Unwatch` withdraws it.
    Waiting {
        request: RequestId,
        code: Code,
    },
    /// The node is going away: dial again once it answers; `in_ms` is for older clients alone.
    GoAway {
        in_ms: u32,
    },
}

impl Control {
    const KINDS: u8 = 19;

    pub fn heard(bytes: &[u8]) -> Option<Heard<Control>> {
        heard(bytes, Control::KINDS)
    }

    pub fn most_encoded_bytes(&self) -> usize {
        match self {
            Control::Hello(_) | Control::Proof(_) => WS_MESSAGE,
            Control::Challenge(_)
            | Control::Welcome(_)
            | Control::Publish { .. }
            | Control::Unpublish { .. }
            | Control::Subscribe { .. }
            | Control::Unsubscribe { .. }
            | Control::Watch { .. }
            | Control::Unwatch { .. }
            | Control::Published { .. }
            | Control::Subscribed { .. }
            | Control::Subscribers { .. }
            | Control::Watching { .. }
            | Control::Announce { .. }
            | Control::Ended { .. }
            | Control::Refused { .. }
            | Control::Waiting { .. }
            | Control::GoAway { .. } => CONTROL_BYTES as usize,
        }
    }
}

abi::words! {
    pub enum Start {
        /// The cached latest group first, then everything new.
        Latest = 0,
        /// Only what is published from now on.
        Next = 1,
    }
}

abi::words! {
    pub enum End {
        TrackEnded = 0,
        PublisherGone = 1,
        GrantRevoked = 2,
    }
}

abi::words! {
    pub enum Code {
        BadProof = 0,
        /// The program wrote no grant that covers this account, room and track.
        NotGranted = 1,
        /// A subscribe to a track no one publishes.
        Unknown = 2,
        /// The track is published already, by another account.
        Duplicate = 3,
        /// An object or a group over its cap. A name or namespace over its cap is `Malformed`.
        TooLarge = 4,
        Malformed = 5,
        /// A request of a kind or a form this node doesn't know.
        Unsupported = 6,
    }
}

impl Code {
    /// The refusal word a view reads.
    pub fn as_str(self) -> &'static str {
        match self {
            Code::BadProof => "bad_proof",
            Code::NotGranted => "not_granted",
            Code::Unknown => "unknown_track",
            Code::Duplicate => "duplicate_track",
            Code::TooLarge => "too_large",
            Code::Malformed => "malformed_request",
            Code::Unsupported => "unsupported",
            Code::Other(_) => "refused",
        }
    }
}

/// The first bytes of a group stream: 4 + 8 = 12. Objects follow, each a `u32` little-endian
/// length then its bytes, numbered 0, 1, 2… in stream order, until FIN (the group is complete)
/// or RESET (the group was abandoned). The group's priority is the track's, which the node
/// knows from `Publish`/`Announce`; it is not a per-group header field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct GroupHeader {
    pub alias: Alias,
    pub group: u64,
}

impl GroupHeader {
    /// The header's encoded width.
    pub const LEN: usize = 12;
}

/// A datagram's first bytes: 4 + 8 + 4 = 16, then the payload to the datagram's end.
#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct DatagramHeader {
    pub alias: Alias,
    pub group: u64,
    pub object: u32,
}

impl DatagramHeader {
    /// The header's encoded width.
    pub const LEN: usize = 16;
}

/// One binary websocket message.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum WsFrame {
    Control(Control),
    /// A whole stream-mode group or a slice of it; `end` says how the group stands after this
    /// slice. A group is delivered in frames of at most [`WS_MESSAGE`] encoded so one big group
    /// does not starve control.
    Group {
        header: GroupHeader,
        objects: Vec<Vec<u8>>,
        end: Ending,
    },
    Datagram {
        header: DatagramHeader,
        payload: Vec<u8>,
    },
}

impl WsFrame {
    const KINDS: u8 = 3;
    const CONTROL: u8 = 0;

    pub fn heard(bytes: &[u8]) -> Option<Heard<WsFrame>> {
        let (&kind, rest) = bytes.split_first()?;
        if kind == WsFrame::CONTROL {
            return Some(match Control::heard(rest)? {
                Heard::Known(control) => Heard::Known(WsFrame::Control(control)),
                Heard::Later { kind, request } => Heard::Later { kind, request },
            });
        }
        heard(bytes, WsFrame::KINDS)
    }
}

abi::words! {
    /// How a group stands after a websocket slice of it: more follows; it is complete; or it is
    /// cut, by its publisher or on the way, and nothing more of it comes. What a QUIC group stream
    /// says with its FIN, [`GROUP_COMPLETE`] or reset, said in the frame, so a subscriber never
    /// infers a cut from the next group starting.
    pub enum Ending {
        More = 0,
        Complete = 1,
        Cut = 2,
    }
}

/// The name of halo's lane between nodes, for both streams and datagrams, as the halo role's
/// table lists it.
pub const LANE: &str = "ducktape/live";

/// What a live-lane stream carries, in its halo hello's meta: control messages (length-prefixed
/// [`Forward`]) or one group ([`GroupHeader`] then objects, the alias as the node that asked
/// `Subscribe` picked it, then [`GROUP_COMPLETE`] when the group completes; an end without it
/// is a group abandoned, which a path that cannot reset says this way).
///
/// A stream of a kind added later is answered with one [`Forward::Unheard`].
///
/// `Carried` is one client's whole session carried from a linked network: the client proved its
/// key to a node of `network`, a validator this network's crosspond link trusts, whose identity
/// role names it `account` there, and which signs so ([`carried_preimage`]) for the node it
/// carries to, so that node can show the rest of its network whom it speaks for. The stream
/// carries the session as a websocket does, each [`WsFrame`] after a `u32` little-endian length,
/// past the handshake: the session acts here as that foreign account's alias. `Guest` is the
/// same without the signature, so the node that takes it has no proof to show the others.
///
/// `Proven` is a control stream that says whom each word is for with a [`Speaker`], wherever the
/// node that speaks holds one. A reader of it answers [`TAKEN`]; one that knows no such stream
/// lets it go, unheard or without a word, and is told the same in the plain words on a `Control`
/// stream: `Announce`, `Subscribe`, `Count` and `Unsubscribe`. So `Carried` is let go by a node
/// that knows only `Guest`, and asked again as that.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum LaneMeta {
    Control,
    Group,
    Guest {
        network: [u8; 32],
        account: Account,
    },
    Carried {
        network: [u8; 32],
        account: Account,
        signature: Vec<u8>,
    },
    Proven,
}

/// What a node writes back on a [`LaneMeta::Proven`] stream it takes. Anything else is one it did
/// not take: a [`Forward::Unheard`] leads with its length, which is never this.
pub const TAKEN: u8 = 1;

/// What a linked network's validator signs under [`CARRIED_NAMESPACE`], back to back: the chain
/// carried to, the node there that takes the session, and the user as its own network names it.
pub fn carried_preimage(
    chain: &[u8; 32],
    node: &[u8],
    network: &[u8; 32],
    account: Account,
) -> Vec<u8> {
    let account = account.to_le_bytes();
    [chain.as_slice(), node, network.as_slice(), &account].concat()
}

/// Whom a node speaks for when it is not itself: each node checks it on its own, and takes
/// neither an account nor a grant from the node that says it. It gains no way of speaking: a
/// later one is a kind of [`Forward`] of its own, which a node with no name for it passes over.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Speaker {
    /// A client's key, by the [`Proof`] of the session it opened at the node that speaks: that
    /// node carries what the client says and hears until the key is revoked.
    Client {
        scheme: Scheme,
        key: Vec<u8>,
        nonce: [u8; 32],
        signature: Vec<u8>,
    },
    /// A linked network's user, by the word of the validator that carried it to the node that
    /// speaks ([`carried_preimage`]).
    Guest {
        network: [u8; 32],
        account: Account,
        carrier: Vec<u8>,
        signature: Vec<u8>,
    },
    /// The room's program: the sessions role names the node that speaks as the leader of the
    /// room's session.
    Leader,
}

impl LaneMeta {
    const KINDS: u8 = 5;

    pub fn heard(meta: &[u8]) -> Option<Heard<LaneMeta>> {
        heard(meta, LaneMeta::KINDS)
    }
}

/// The length prefix that ends a complete lane group: no object is this long.
pub const GROUP_COMPLETE: u32 = u32::MAX;

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Forward {
    /// Who holds which track, and at what priority its groups are served, told to every member.
    /// `up` without a proof of `by`: the sending node's own word, in the plain words every node
    /// reads. A track that went up in an `AnnounceFor` comes down with `up: false` too.
    Announce {
        track: Track,
        by: Account,
        mode: Mode,
        priority: Priority,
        up: bool,
    },
    /// A node asks the publisher's node for a track in the plain words, once for all its
    /// subscribers that no `SubscribeFor` names, tells how many they are in a `Count`, and takes
    /// the ask back in an `Unsubscribe`.
    Subscribe {
        request: RequestId,
        track: Track,
    },
    Unsubscribe {
        request: RequestId,
    },
    /// The publisher's node took our forwarding ask: `latest` is the group its cache holds now,
    /// which the asking node answers its first local subscriber's `Subscribed` with. The alias
    /// is the one we asked with and the publisher and mode came with the `Announce`, so the ack
    /// carries only what the asking node did not already know.
    Forwarded {
        request: RequestId,
        latest: Option<u64>,
    },
    Ended {
        request: RequestId,
        reason: End,
    },
    Refused {
        request: RequestId,
        code: Code,
    },
    /// How many subscribers a `Subscribe` stands for, by the asking node's own word.
    Count {
        request: RequestId,
        count: u32,
    },
    /// Ends the burst that a freshly opened control stream leads with: every announce and ask
    /// the sender still holds came before it, so the reader ends whatever this sender told it
    /// before the stream reopened and did not repeat.
    Resynced,
    /// A track is up at the sending node, published by `speaker`.
    AnnounceFor {
        track: Track,
        mode: Mode,
        priority: Priority,
        speaker: Speaker,
    },
    /// A node asks the publisher's node for a track for `listener`, a subscriber of its own,
    /// which is `speaker`. `request` is the same for every listener of the track: the track is
    /// sent under it once, for as long as the publisher's node lets one of them hear it. The
    /// first one is replayed the cached group, so the asking node's cache holds what the
    /// publisher's does and serves its own `Latest` subscribers.
    SubscribeFor {
        request: RequestId,
        track: Track,
        listener: ListenerId,
        speaker: Speaker,
    },
    /// That listener is gone.
    UnsubscribeFor {
        track: Track,
        listener: ListenerId,
    },
    /// The reader has no name for the kind of message or stream it was sent: `request` is the
    /// one that message was about, as its sender numbered it, 0 for none. A stream of a kind the
    /// reader doesn't know carries this back alone, then ends.
    Unheard {
        request: RequestId,
        kind: u8,
    },
}

impl Forward {
    const KINDS: u8 = 12;

    pub fn heard(bytes: &[u8]) -> Option<Heard<Forward>> {
        heard(bytes, Forward::KINDS)
    }
}

/// Whether a track name is one the node takes: within its cap, `/`-separated with no empty
/// segment and no `..`.
pub fn well_named(name: &str) -> bool {
    let fits = !name.is_empty() && name.len() <= MAX_TRACK_NAME;
    let segments_hold = name
        .split('/')
        .all(|segment| !segment.is_empty() && segment != "..");
    fits && segments_hold
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_segments_with_nothing_empty_and_no_parent_step() {
        assert!(well_named("presence/42"));
        assert!(well_named("doc"));
        assert!(!well_named(""));
        assert!(!well_named("a//b"));
        assert!(!well_named("/a"));
        assert!(!well_named("a/"));
        assert!(!well_named("a/../b"));
        assert!(!well_named(&"x".repeat(MAX_TRACK_NAME + 1)));
        assert!(well_named(&"x".repeat(MAX_TRACK_NAME)));
    }

    #[test]
    fn the_headers_are_fixed_width() {
        let group = GroupHeader { alias: 1, group: 2 };
        let datagram = DatagramHeader {
            alias: 1,
            group: 2,
            object: 3,
        };
        assert_eq!(abi::encode(&group).len(), GroupHeader::LEN);
        assert_eq!(abi::encode(&datagram).len(), DatagramHeader::LEN);
    }

    #[test]
    fn a_handshake_message_takes_its_schemes_bytes_and_a_request_only_its_names() {
        let scheme_bytes = vec![0; 2 * CONTROL_BYTES as usize];
        let hello = Control::Hello(Hello {
            chain: [0; 32],
            scheme: Scheme::MlDsa65,
            key: scheme_bytes.clone(),
        });
        let proof = Control::Proof(Proof {
            signature: scheme_bytes,
        });
        for control in [hello, proof] {
            let framed = abi::encode(&WsFrame::Control(control.clone()));
            assert!(framed.len() > CONTROL_BYTES as usize);
            assert!(framed.len() <= control.most_encoded_bytes());
        }
        let largest = Control::Proof(Proof {
            signature: vec![0; slhdsa::PROOF_LEN],
        });
        let framed = abi::encode(&WsFrame::Control(largest.clone()));
        assert!(framed.len() <= largest.most_encoded_bytes());
        let watch = Control::Watch {
            request: 1,
            namespace: "n".repeat(CONTROL_BYTES as usize),
        };
        assert!(abi::encode(&watch).len() > watch.most_encoded_bytes());
    }
}
