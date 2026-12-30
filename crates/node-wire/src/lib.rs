//! What a node and its clients say to each other over `/v1`, every message and route once: the node,
//! its own clients and the app link this crate, and a browser build does too.
pub mod capabilities;
pub mod follows;
pub mod health;
pub mod setup;
pub mod storage;
pub mod tells;
pub mod traffic;

pub use setup::{
    Join, OnboardingAsk, OnboardingFile, OnboardingPage, Said, Setup, SetupAnswer, SetupAsk, Shape,
    ShapesAsk, Waiting, Watching,
};

use abi::chain::{Body, Layer, Preconfirm, Tip};
use abi::prove::StateProof;
use abi::{ProgramId, ProgramRoot, Receipt, Refusal, Root, reason};
use borsh::{BorshDeserialize, BorshSerialize};

pub const NODE_CONTRACT: u32 = 13;
pub const ADMIN: &str = "$admin";
pub const CONSENT: &str = "$consent";
pub const HOLD_HEADER: &str = "ducktape-hold";
/// On the answer of a blobs hold: the height past which the node has every blob the blocks released.
pub const HOLD_REACHES_HEADER: &str = "ducktape-hold-reaches";
/// On a status: the first height from which the node holds every block through the status's own, one
/// past it where it does not hold that one either.
pub const BLOCKS_FROM_HEADER: &str = "ducktape-blocks-from";
pub const OUTCOMES_HEADER: &str = "ducktape-blob-outcomes";
pub const READ_HEADER: &str = "ducktape-read";
pub const HALO_HEADER: &str = "ducktape-halo";
pub const NO_HALO: &str = "none";
pub const SOCKET_PROTOCOL: &str = "ducktape";
const SOCKET_READ: &str = "ducktape-read.";
const EARLIER_READ: &str = "read=";
pub const HISTORY_WINDOW: u64 = 1024;
pub const MOST_LISTED: u32 = HISTORY_WINDOW as u32 + 1;
pub const SUBMIT_BODY_BYTES: usize = abi::BLOCK_BYTES + size_of::<u32>() + size_of::<bool>();
pub const REQUEST_HEAD_BYTES: usize = 16 << 10;
pub const SESSION_MESSAGE_BYTES: usize = SUBMIT_BODY_BYTES + REQUEST_HEAD_BYTES;

/// The subprotocols a browser offers a socket to carry its read pass, since it can set no header.
/// The node takes `SOCKET_PROTOCOL` of them, and never a pass in the URL, which is logged.
pub fn socket_protocols(pass: &str) -> [String; 2] {
    [SOCKET_PROTOCOL.to_owned(), format!("{SOCKET_READ}{pass}")]
}

/// The read pass a request carries, of its `READ_HEADER`, its `Sec-WebSocket-Protocol` and its URL's
/// query, where an app from before `capabilities::READ_PROTOCOL` puts it and no client here does.
pub fn read_pass<'a>(
    header: Option<&'a str>,
    protocols: Option<&'a str>,
    query: Option<&'a str>,
) -> Option<&'a str> {
    let offered = || {
        let mut offered = protocols?.split(',').map(str::trim);
        offered.find_map(|protocol| protocol.strip_prefix(SOCKET_READ))
    };
    let earlier = || {
        let mut pairs = query?.split('&');
        pairs.find_map(|pair| pair.strip_prefix(EARLIER_READ))
    };
    header.or_else(offered).or_else(earlier)
}

pub mod route {
    pub const STATUS: &str = "/v1/status";
    pub const ARTIFACT: &str = "/v1/artifact";
    pub const CAPABILITIES: &str = "/v1/capabilities";
    pub const TRAFFIC: &str = "/v1/traffic";
    pub const STORAGE: &str = "/v1/storage";
    pub const SUBMIT: &str = "/v1/submit";
    pub const QUERY: &str = "/v1/query";
    pub const SCAN: &str = "/v1/scan";
    pub const SCAN_PINNED: &str = "/v1/scan/pinned";
    pub const PIN: &str = "/v1/pin";
    pub const PIN_CLOSE: &str = "/v1/pin/close";
    pub const BLOB_GET: &str = "/v1/blob/get";
    pub const BLOB_PUT: &str = "/v1/blob/put";
    pub const BLOB_PUT_PART: &str = "/v1/blob/put/part";
    pub const BLOBS_MISSING: &str = "/v1/blobs/missing";
    pub const BLOBS: &str = "/v1/blobs";
    pub const BLOBS_RANGES: &str = "/v1/blobs/ranges";
    pub const BLOBS_RANGES_ZSTD: &str = "/v1/blobs/ranges/zstd";
    pub const BLOBS_SECTIONS: &str = "/v1/blobs/sections";
    pub const BLOBS_SIZES: &str = "/v1/blobs/sizes";
    pub const BLOBS_HOLD: &str = "/v1/blobs/hold";
    pub const BLOBS_ZSTD: &str = "/v1/blobs/zstd";
    pub const BLOBS_HELD: &str = "/v1/blobs/held";
    pub const PROGRAMS: &str = "/v1/programs";
    pub const CATALOG: &str = "/v1/catalog";
    pub const CATALOG_PUT: &str = "/v1/catalog/put";
    pub const PACK: &str = "/v1/pack";
    pub const CORE: &str = "/v1/core";
    pub const CORE_SOURCE: &str = "/v1/core/source";
    pub const CONSENT: &str = "/v1/consent";
    /// `/v1/changes/<program>[?keys]`: a websocket of each block's writes
    /// to the program (`?keys`: the keys alone), a ping carrying the block's
    /// height for a block that wrote nothing there and for each epoch's last
    /// block. A client that stops draining for a whole epoch is cut.
    pub const CHANGES: &str = "/v1/changes";
    pub const WATCH: &str = "/v1/watch";
    pub const HEADS: &str = "/v1/heads";
    pub const BLOCKS: &str = "/v1/blocks";
    pub const BLOCK: &str = "/v1/block";
    pub const TX: &str = "/v1/tx";
    pub const TX_FIND: &str = "/v1/tx/find";
    pub const TX_END: &str = "/v1/tx/end";
    pub const BLOCK_FACTS: &str = "/v1/blocks/facts";
    pub const TXS: &str = "/v1/txs";
    pub const ACTIVITY: &str = "/v1/activity";
    pub const LOGS: &str = "/v1/logs";
    pub const HEALTH: &str = "/v1/health";
    pub const PROVE: &str = "/v1/prove";
    pub const PROVE_PINNED: &str = "/v1/prove/pinned";
    pub const PROVE_CHANGES: &str = "/v1/prove/changes";
    pub const KEPT_CHANGES: &str = "/v1/kept/changes";
    pub const SESSION: &str = "/v1/session";
    pub const ADMIN: &str = "/v1/admin";
    /// What an app before the setup channel took each ask once spoke, answered 426 alone.
    pub const SETUP: &str = "/v1/setup";
    pub const SETUP_ASK: &str = "/v1/setup/ask";
    pub const ACCESS: &str = "/v1/access";
    /// The network's card (`finding::Signed`), by which an introducer finds it for whoever holds its
    /// link. With `?since=<a set's digest, in hex>` it is what an introducer answers of the network
    /// (`finding::Found`), for a device that knows that set and reached the computer by itself.
    pub const CARD: &str = "/v1/card";
    /// Where this computer is ([`super::Whereabouts`]), told only to a computer of the network or a key
    /// that reads as an account of it.
    pub const WHEREABOUTS: &str = "/v1/whereabouts";
    /// Brings what a browser offers (`finding::Offered`) to a network that has no web address, by an
    /// introducer this node knows, and answers with [`super::Introduced`].
    pub const MEET: &str = "/v1/meet";
    pub const SYNC: &str = "/v1/sync";
    pub const SYNC_ZSTD: &str = "/v1/sync?zstd";
    pub const SYNC_HOLD: &str = "/v1/sync/hold";
    pub const SNAPSHOT: &str = "/v1/snapshot";
    pub const SNAPSHOT_LOGS: &str = "/v1/snapshot?logs&packs";
    pub const NETWORK: &str = "/v1/network";
    pub const HALO_SELF: &str = "/v1/halo/self";
    pub const HALO_DOOR: &str = "/v1/halo/door";
    pub const HALO_DOOR_SETTLED: &str = "/v1/halo/door?settled";
    pub const HALO_STANDS: &str = "/v1/halo/stands";
    pub const LISTED: &str = "/v1/listed";
    pub const LANE_CALL: &str = "/v1/lane/call";
    pub const FORK_AS: &str = "/v1/fork/as";
    pub const FORK_ADVANCE: &str = "/v1/fork/advance";
    pub const P2P: &str = "/v1/p2p";
    pub const METRICS: &str = "/metrics";
}

pub fn listed_as(halo: &[u8]) -> String {
    abi::hex(halo)
}

pub fn listed_halo(body: &[u8]) -> Option<Vec<u8>> {
    let named = std::str::from_utf8(body)
        .ok()
        .filter(|key| !key.is_empty())?;
    let byte = |at: usize| u8::from_str_radix(named.get(at..at + 2)?, 16).ok();
    (0..named.len()).step_by(2).map(byte).collect()
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Served {
    Absent,
    Held(Vec<u8>),
    Failed(Refusal),
}

impl Served {
    pub fn framed(held: &[u8]) -> Result<Option<(Served, usize)>, Refusal> {
        let Some((&tag, rest)) = held.split_first() else {
            return Ok(None);
        };
        match tag {
            1 => Ok(prefixed(rest).map(|(body, used)| (Served::Held(body.to_vec()), 1 + used))),
            tag => Served::bare(tag, rest),
        }
    }

    pub fn ranged(held: &[u8], len: usize) -> Result<Option<(Served, usize)>, Refusal> {
        let Some((&tag, rest)) = held.split_first() else {
            return Ok(None);
        };
        match tag {
            1 => Ok(rest
                .get(..len)
                .map(|body| (Served::Held(body.to_vec()), 1 + len))),
            tag => Served::bare(tag, rest),
        }
    }

    pub fn held(self) -> Result<Option<Vec<u8>>, Refusal> {
        match self {
            Served::Absent => Ok(None),
            Served::Held(framed) => Ok(Some(framed)),
            Served::Failed(refusal) => Err(refusal),
        }
    }

    fn bare(tag: u8, rest: &[u8]) -> Result<Option<(Served, usize)>, Refusal> {
        match tag {
            0 => Ok(Some((Served::Absent, 1))),
            2 => {
                let Some((_, reason)) = prefixed(rest) else {
                    return Ok(None);
                };
                let Some((_, sentence)) = prefixed(&rest[reason..]) else {
                    return Ok(None);
                };
                let refusal = abi::decode(&rest[..reason + sentence])?;
                Ok(Some((Served::Failed(refusal), 1 + reason + sentence)))
            }
            tag => Err(Refusal::new(
                abi::reason::PROTOCOL,
                format!("a blob answer's record opens with {tag}, not 0, 1 or 2"),
            )),
        }
    }
}

fn prefixed(held: &[u8]) -> Option<(&[u8], usize)> {
    let len = u32::from_le_bytes(*held.first_chunk::<4>()?) as usize;
    let body = held.get(4..)?.get(..len)?;
    Some((body, 4 + len))
}

/// Read by hand, so a node whose status this reader cannot read is named by the contract it speaks.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize)]
pub struct Status {
    pub network: String,
    pub time: u64,
    pub block_time_ms: u64,
    pub epoch_length: u64,
    pub height: u64,
    pub tip: [u8; 32],
    pub root: Root,
    pub epoch: u64,
    pub identity: Vec<u8>,
    pub contract: u32,
    /// The digest of this network's genesis block: what a client salts the
    /// network's name with to name the chain (`<network>#<salt>`).
    pub genesis: [u8; 32],
    pub roles: abi::Roles,
}

/// How every status starts, whatever contract its node speaks: a client learns here which node
/// answered and at which contract, whether or not it reads the rest.
#[derive(Clone, Debug, PartialEq, Eq, BorshDeserialize)]
pub struct StatusHead {
    pub network: String,
    pub time: u64,
    pub block_time_ms: u64,
    pub epoch_length: u64,
    pub height: u64,
    pub tip: [u8; 32],
    pub root: Root,
    pub epoch: u64,
    pub identity: Vec<u8>,
    pub contract: u32,
}

impl StatusHead {
    pub fn of(mut status: &[u8]) -> Option<StatusHead> {
        StatusHead::deserialize(&mut status).ok()
    }
}

impl BorshDeserialize for Status {
    fn deserialize_reader<R: borsh::io::Read>(reader: &mut R) -> borsh::io::Result<Self> {
        let head = StatusHead::deserialize_reader(reader)?;
        let mut rest = || -> borsh::io::Result<([u8; 32], abi::Roles)> {
            Ok((
                <[u8; 32]>::deserialize_reader(reader)?,
                abi::Roles::deserialize_reader(reader)?,
            ))
        };
        let (genesis, roles) = rest().map_err(|error| {
            borsh::io::Error::new(
                borsh::io::ErrorKind::InvalidData,
                format!(
                    "this node speaks contract {}, whose status this reader does not read: {error}",
                    head.contract
                ),
            )
        })?;
        Ok(Status {
            network: head.network,
            time: head.time,
            block_time_ms: head.block_time_ms,
            epoch_length: head.epoch_length,
            height: head.height,
            tip: head.tip,
            root: head.root,
            epoch: head.epoch,
            identity: head.identity,
            contract: head.contract,
            genesis,
            roles,
        })
    }
}

/// The artifact origin a node's settings name and the page origins its loader takes messages from.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Artifact {
    pub origin: String,
    pub pages: Vec<String>,
}

impl Status {
    pub fn anchor(&self) -> Tip {
        Tip {
            height: self.height,
            id: self.tip,
        }
    }

    pub fn epoch_of_the_tip(&self) -> u64 {
        self.epoch_of(self.height)
    }

    /// The epoch the block after the tip is of.
    pub fn epoch_after_the_tip(&self) -> u64 {
        self.epoch_of(self.height + 1)
    }

    fn epoch_of(&self, height: u64) -> u64 {
        height.checked_div(self.epoch_length).unwrap_or_default()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Submit {
    pub frame: Vec<u8>,
    pub preconfirm: Preconfirm,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Play {
    pub body: Body,
    pub preconfirm: Preconfirm,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct LaneCall {
    pub node: Vec<u8>,
    pub lane: String,
    pub meta: Vec<u8>,
    pub body: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Submitted {
    Pooled,
    Preconfirmed(Receipt),
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum PartPut {
    Held(u64),
    Submitted(Submitted),
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Query {
    pub layer: Layer,
    pub ask: Ask,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Ask {
    Signed(Vec<u8>),
    Unsigned { target: ProgramId, payload: Vec<u8> },
}

/// A scan read from the state a pin holds: its query's layer is the confirmed one.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct PinnedScan {
    pub pin: u64,
    pub query: Query,
}

/// What `/v1/pin/close` may carry, read with `abi::open::read`: the lowest height the close it is
/// answered with may be at. An empty body names none, and a node from before it reads no body, so
/// a reader checks the head it is answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct PinClose {
    pub floor: u64,
}

/// A head a node pins for a reader: every read naming the pin sees that block's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Pinned {
    pub pin: u64,
    pub head: Head,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct SessionAsk {
    pub id: u64,
    pub pass: Option<String>,
    pub asked: SessionAsked,
}

impl SessionAsk {
    pub fn message(&self) -> Result<Vec<u8>, Refusal> {
        let message = abi::encode(self);
        let bytes = message.len();
        let too_long = bytes > SESSION_MESSAGE_BYTES;
        if too_long {
            let why = format!(
                "the ask is {bytes} bytes and a session takes at most {SESSION_MESSAGE_BYTES} in one"
            );
            return Err(Refusal::new(reason::CAPACITY, why));
        }
        Ok(message)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum SessionAsked {
    Route { route: SessionRoute, body: Vec<u8> },
    Release(u64),
    Heads,
    Follow(Follow),
    Watch { follow: u64, watch: Watch },
    Lane(LaneCall),
}

/// What a follow of one program carries, as `/v1/watch/<program>` reads it from its query.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Follow {
    pub program: ProgramId,
    pub keys: bool,
    pub flushed: bool,
    pub writes: Writes,
    pub seed: bool,
}

/// Which of its program's writes a follow is told; the answers it stands for come whatever these are.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Writes {
    Every,
    /// Those of keys under one of these prefixes; none, where it names none.
    Under(Vec<Vec<u8>>),
}

impl Follow {
    pub fn keys(program: impl Into<ProgramId>) -> Follow {
        Follow {
            program: program.into(),
            keys: true,
            flushed: false,
            writes: Writes::Every,
            seed: false,
        }
    }

    pub fn seeded(program: impl Into<ProgramId>, prefixes: &[Vec<u8>]) -> Follow {
        Follow {
            program: program.into(),
            keys: false,
            flushed: false,
            writes: Writes::Under(prefixes.to_vec()),
            seed: true,
        }
    }

    /// The socket that carries this follow alone, for a node that serves none on a session.
    pub fn socket(&self) -> String {
        let named = [
            (self.keys, "keys"),
            (self.flushed, "flushed"),
            (self.seed, "seed"),
        ];
        let named = named.into_iter().filter(|(asked, _)| *asked);
        let mut words: Vec<String> = named.map(|(_, word)| word.to_owned()).collect();
        let prefixes = match &self.writes {
            Writes::Every => [].iter(),
            Writes::Under(prefixes) => prefixes.iter(),
        };
        words.extend(prefixes.map(|prefix| format!("prefix={}", abi::hex(prefix))));
        let query = match words.is_empty() {
            true => String::new(),
            false => format!("?{}", words.join("&")),
        };
        format!("{}/{}{query}", route::WATCH, self.program)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum SessionRoute {
    Pin,
    PinClose,
    ScanPinned,
    ProvePinned,
    Blobs,
    Submit,
    Tx,
    BlockFacts,
    Status,
    Catalog,
}

impl SessionRoute {
    pub fn path(self) -> &'static str {
        match self {
            SessionRoute::Pin => route::PIN,
            SessionRoute::PinClose => route::PIN_CLOSE,
            SessionRoute::ScanPinned => route::SCAN_PINNED,
            SessionRoute::ProvePinned => route::PROVE_PINNED,
            SessionRoute::Blobs => route::BLOBS,
            SessionRoute::Submit => route::SUBMIT,
            SessionRoute::Tx => route::TX,
            SessionRoute::BlockFacts => route::BLOCK_FACTS,
            SessionRoute::Status => route::STATUS,
            SessionRoute::Catalog => route::CATALOG,
        }
    }

    pub fn pins(self) -> bool {
        matches!(self, SessionRoute::Pin | SessionRoute::PinClose)
    }

    pub fn carrying(path: &str) -> Option<SessionRoute> {
        const CARRIED: [SessionRoute; 10] = [
            SessionRoute::Pin,
            SessionRoute::PinClose,
            SessionRoute::ScanPinned,
            SessionRoute::ProvePinned,
            SessionRoute::Blobs,
            SessionRoute::Submit,
            SessionRoute::Tx,
            SessionRoute::BlockFacts,
            SessionRoute::Status,
            SessionRoute::Catalog,
        ];
        CARRIED.into_iter().find(|carried| carried.path() == path)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct SessionTold {
    pub id: u64,
    pub told: Told,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Told {
    Status(u16),
    Body(Vec<u8>),
    Ended,
    Cut(String),
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Admin {
    Shutdown,
    LogFilter(String),
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct ConsentAsk {
    pub account: u64,
    pub generation: u64,
    pub expires_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Consented {
    pub key: Vec<u8>,
    pub proof: Vec<u8>,
}

pub use abi::role::halo::CatalogAsk;

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct CatalogPage {
    pub offered: Vec<Offered>,
    pub next: Option<String>,
}

/// The kind of the blob a network keeps a node or a halo binary as.
pub const CORE_KIND: &str = "core";

/// Asks for the core the node's release channel offers, once each binary of it named here is on the
/// node's disk, where `/v1/catalog/put` puts it from.
#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct CoreAsk {
    pub take: Vec<abi::BlobId>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct CoreOffer {
    /// The key of the node that answers.
    pub node: Vec<u8>,
    /// The newest protocol version that node itself executes.
    pub executes: u64,
    /// The commit the offered core was built from, as a node that runs it tells it (`Runs`).
    pub commit: Option<abi::BlobId>,
    /// Empty where the channel's core is older than the node's own: no network goes back to it.
    pub platforms: Vec<CorePlatform>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct CorePlatform {
    pub name: String,
    pub node: CoreBinary,
    pub halo: CoreBinary,
}

/// Where the binaries of the core the release channel offers come from, which a vote for it carries
/// (`abi::protocol::Source`): none where the channel does not say it. It is of `CoreOffer::commit`
/// only while the channel offers that core, so a vote takes it where the two commits are one.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct CoreSource {
    pub source: Option<abi::open::Open<abi::protocol::Source>>,
}

/// A binary as the blob of kind `core` a network keeps it as, and the binary's own length.
#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct CoreBinary {
    pub blob: abi::BlobId,
    pub len: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Offered {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub roles: Vec<String>,
    pub view: bool,
    pub founded: bool,
    pub required: bool,
    pub needs: Vec<String>,
    pub needed_by: Vec<String>,
    pub code: abi::BlobId,
    pub code_len: u64,
    pub params: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct PackPage {
    pub packed: Vec<abi::open::Open<Packed>>,
    pub next: Option<String>,
}

/// One blob the node's programs pack holds, by the pack's name for it and under the kind a network keeps it as.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Packed {
    pub name: String,
    pub kind: String,
    pub blob: abi::BlobId,
    pub len: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Sealed {
    pub to: [u8; 32],
    pub file: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Change {
    pub height: u64,
    pub root: Root,
    pub writes: Vec<(Vec<u8>, Option<Vec<u8>>)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Head {
    pub height: u64,
    pub id: [u8; 32],
    pub time: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Watch {
    Ask { id: u32, frame: Vec<u8> },
    Drop { id: u32 },
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Pushed {
    Answer {
        id: u32,
        height: u64,
        outcome: Outcome,
    },
    Block {
        height: u64,
        root: Root,
        writes: Vec<(Vec<u8>, Option<Vec<u8>>)>,
        answers: Vec<(u32, Outcome)>,
    },
    /// A predicted frame over block `height` that moved the flushed layer: its keys, no values.
    Flushed {
        height: u64,
        writes: Vec<(Vec<u8>, Option<Vec<u8>>)>,
        answers: Vec<(u32, Outcome)>,
    },
    Seed {
        height: u64,
        entries: Vec<(Vec<u8>, Vec<u8>)>,
    },
    Seeded {
        height: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Outcome {
    Answered(Vec<u8>),
    Refused(Refusal),
    Moved,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct MissingAsk {
    pub after: Option<abi::BlobId>,
    pub limit: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct MissingPage {
    pub missing: Vec<abi::BlobId>,
    pub next: Option<abi::BlobId>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Blocks {
    pub before: Option<u64>,
    pub limit: u32,
    pub most: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Page {
    pub blocks: Vec<Finalized>,
    pub listed_from: Option<u64>,
}

/// One finalized block, by height or by its id (the block digest).
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum BlockRef {
    Height(u64),
    Id([u8; 32]),
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct BlockAsk {
    pub by: BlockRef,
    pub most: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Tx {
    pub hash: [u8; 32],
    pub signer: Vec<u8>,
    pub anchor: Tip,
    pub target: String,
    pub size: u32,
    pub payload: Option<Vec<u8>>,
    pub receipt: Option<Receipt>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Finalized {
    pub height: u64,
    pub id: [u8; 32],
    pub parent: [u8; 32],
    pub time: u64,
    pub epoch: u64,
    pub proposer: Option<Vec<u8>>,
    pub txs: Vec<Tx>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum TxRef {
    At { height: u64, position: u32 },
    Hash([u8; 32]),
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct TxAsk {
    pub tx: TxRef,
    pub most: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Located {
    pub height: u64,
    pub position: u32,
    pub time: u64,
    pub tx: Tx,
}

/// The transaction of this hash, its payload only when it is at most `most` bytes.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct TxFind {
    pub hash: [u8; 32],
    pub most: u32,
}

/// Where a transaction landed, or, with none, that no block of `covers` carries it.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct TxFound {
    pub located: Option<Located>,
    pub covers: Option<Covers>,
}

/// What became of the transaction of this hash, whose op waited past the run its block gave it.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct TxEndAsk {
    pub hash: [u8; 32],
}

/// An op that waited past its own run waits still, or ended in the block at `height` with `outcome`,
/// which is the op's own: its receipt says only what the run before the wait did. A node answers it as
/// an `Open`, so that a kind may be added.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum TxEnd {
    Waits,
    Ended { height: u64, outcome: abi::Outcome },
}

/// The unbroken run of blocks a node keeps and read for its answer, both ends in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Covers {
    pub from: u64,
    pub through: u64,
}

/// A page of block facts, newest first, below `before` when it is given.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct FactsAsk {
    pub before: Option<u64>,
    pub limit: u32,
}

/// One finalized block without its transactions: `txs` counts them.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Facts {
    pub height: u64,
    pub id: [u8; 32],
    pub parent: [u8; 32],
    pub time: u64,
    pub epoch: u64,
    pub proposer: Option<Vec<u8>>,
    pub txs: u32,
}

/// The facts a `FactsAsk` reaches, and the lowest height this node lists.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct FactsPage {
    pub blocks: Vec<Facts>,
    pub listed_from: Option<u64>,
}

/// A transaction's place on the chain: its block's height and its position in that block.
#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct TxPlace {
    pub height: u64,
    pub position: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct KeptAfter {
    pub after: Option<u64>,
    pub limit: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct KeptChange {
    pub epoch: u64,
    pub height: u64,
    pub programs: Vec<ProgramRoot>,
    pub validators: Vec<Vec<u8>>,
    pub validators_proof: StateProof,
    pub block: Vec<u8>,
    pub certificate: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct KeptChanges {
    pub changes: Vec<KeptChange>,
    pub next: Option<u64>,
}

/// The transactions older than `before` down to block `oldest`, newest first, sent to `target` when it is given.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct TxRange {
    pub before: Option<TxPlace>,
    pub oldest: u64,
    pub target: Option<String>,
    pub limit: u32,
}

/// A transaction as a list shows it: no payload, and of its receipt only whether it applied.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct TxSummary {
    pub height: u64,
    pub position: u32,
    pub time: u64,
    pub hash: [u8; 32],
    pub signer: Vec<u8>,
    pub anchor: Tip,
    pub target: String,
    pub size: u32,
    pub applied: Option<bool>,
}

/// The rows a `TxRange` page answers, and the `before` that reads on while the range holds more.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct TxPage {
    pub txs: Vec<TxSummary>,
    pub next: Option<TxPlace>,
}

/// Every member of the current epoch as this node sees it (`/v1/network`).
/// `height` is this node's applied tip and no row's `signed` exceeds it,
/// so "44 behind" is `height - signed`, by this node's measure.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Network {
    pub height: u64,
    /// The epoch's members, validators and residents alike, in key order.
    pub members: Vec<PeerStatus>,
}

/// One member. `signed` is the height of the newest block this node
/// applied that the member sent a finalize vote for, as this node's
/// consensus engine heard it. A vote that lands after its block's
/// certificate reached quorum counts too; one for a block this node has
/// not applied counts once it does. The vote's sender is authenticated but
/// its signature is not checked, so a validator can misstate only its own
/// row. `None` for a member not seated as a validator this epoch (a
/// resident), and for a validator not heard since this node started.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct PeerStatus {
    pub key: Vec<u8>,
    pub signed: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum HaloSelf {
    Unregistered,
    Dialing {
        at: String,
    },
    Reached {
        at: String,
    },
    Unreachable {
        at: String,
        reason: String,
    },
    /// The node is seated with no direct halo address, so it dials none.
    Unaddressed,
}

/// How a halo stands on the network that lists it: its key there, whether the account it names owns it or is still
/// asked, and each grant it would accept that its computer cannot do, by name, with why.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct HaloStands {
    pub key: Vec<u8>,
    pub owned: bool,
    pub lacks: Vec<(String, String)>,
}

/// The `host:port` of the halo of the computer that answers at each address it has now.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Whereabouts {
    pub computer: Vec<u8>,
    /// Reached by the devices on a network of its own: its Wi-Fi, or a private one such as Tailscale.
    pub inside: Vec<String>,
    /// Reached from anywhere, where its router lets the device through.
    pub outside: Vec<String>,
}

/// What a computer of a network says back to a browser that an introducer brought.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Introduced {
    /// Its end of the link by WebRTC, as SDP.
    pub answer: String,
    /// Each `address:port` of that introducer. The computer goes toward the browser once a check the
    /// browser sends there shows where it is, so it is sent after those to the computer itself.
    pub introducer: Vec<String>,
}

/// The UDP port of this computer that only keys the node knows come in by, over IPv6 or through a port
/// its router opened.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct HaloDoor {
    pub port: u16,
    pub router: abi::open::Open<OnRouter>,
    /// The system of the node's computer keeps it from the devices on that computer's own network, as macOS does until
    /// a person allows it.
    pub kept_from_beside: abi::open::Later<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum OnRouter {
    /// `router_port = false`: a person may still open the port by hand.
    Unasked,
    Asking,
    /// This computer has an address of the internet's own, so no router stands before it.
    Unneeded,
    Open {
        port: u16,
    },
    Refused {
        why: String,
    },
    /// The router is itself behind another one, so no port of its own leads to it from outside.
    Behind,
}

pub mod activity {
    use abi::AccountNumber;
    use abi::{ProgramId, Refusal};
    use borsh::{BorshDeserialize, BorshSerialize};

    #[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    pub struct PageRequest {
        pub after: Option<Vec<u8>>,
        pub limit: Option<u64>,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    pub struct PageResponse<T> {
        pub height: u64,
        pub items: Vec<T>,
        pub next: Option<Vec<u8>>,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    pub struct Frame {
        pub height: u64,
        pub position: u32,
        pub time: u64,
        pub signer: Vec<u8>,
        pub target: ProgramId,
        pub applied: bool,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    pub struct Used {
        pub account: AccountNumber,
        pub program: ProgramId,
        pub frames: u64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    pub struct Indexed {
        pub from: u64,
        pub height: u64,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    pub enum Query {
        Acted {
            account: AccountNumber,
            page: PageRequest,
        },
        Signed {
            key: Vec<u8>,
            page: PageRequest,
        },
        Used {
            page: PageRequest,
        },
        Frames {
            page: PageRequest,
        },
        Indexed,
        Refusal {
            height: u64,
            position: u32,
        },
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    pub enum Reply {
        Frames(PageResponse<Frame>),
        Used(PageResponse<Used>),
        Indexed(Indexed),
        Refusal(Option<Refusal>),
    }
}

pub mod snapshot {
    use borsh::{BorshDeserialize, BorshSerialize};

    #[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    pub struct Ask {
        pub resume: Option<Resume>,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    pub struct Resume {
        pub height: u64,
        pub path: String,
        pub offset: u64,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    pub struct Part {
        pub path: String,
        pub len: u64,
        pub from: u64,
    }
}

#[cfg(test)]
mod tests;
