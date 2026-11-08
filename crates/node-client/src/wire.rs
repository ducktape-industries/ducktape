pub mod capabilities;
pub mod storage;
pub mod traffic;

use abi::Receipt;
use abi::chain::{Layer, Preconfirm, Tip};
use abi::{ProgramId, Refusal, Root};
use borsh::{BorshDeserialize, BorshSerialize};

pub const NODE_CONTRACT: u32 = 13;
pub const ADMIN: &str = "$admin";
pub const EGRESS: &str = "$egress";
pub const MODEL_ACCOUNTS: &str = "$model-accounts";
pub const CONSENT: &str = "$consent";
pub const HOLD_HEADER: &str = "ducktape-hold";
pub const READ_HEADER: &str = "ducktape-read";
pub const READ_PARAM: &str = "read";
pub const HISTORY_WINDOW: u64 = 1024;
pub const MOST_LISTED: u32 = HISTORY_WINDOW as u32 + 1;

pub mod route {
    pub const STATUS: &str = "/v1/status";
    pub const CAPABILITIES: &str = "/v1/capabilities";
    pub const TRAFFIC: &str = "/v1/traffic";
    pub const STORAGE: &str = "/v1/storage";
    pub const STORAGE_HOLDINGS: &str = "/v1/storage/holdings";
    pub const SUBMIT: &str = "/v1/submit";
    pub const QUERY: &str = "/v1/query";
    pub const BLOB_GET: &str = "/v1/blob/get";
    pub const BLOB_PUT: &str = "/v1/blob/put";
    pub const BLOB_PUT_PART: &str = "/v1/blob/put/part";
    pub const BLOB_MISSING: &str = "/v1/blob/missing";
    pub const BLOBS: &str = "/v1/blobs";
    pub const BLOBS_RANGES: &str = "/v1/blobs/ranges";
    pub const BLOBS_HOLD: &str = "/v1/blobs/hold";
    pub const BLOBS_ZSTD: &str = "/v1/blobs/zstd";
    pub const BLOBS_HELD: &str = "/v1/blobs/held";
    pub const PROGRAMS: &str = "/v1/programs";
    pub const CATALOG: &str = "/v1/catalog";
    pub const CATALOG_PUT: &str = "/v1/catalog/put";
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
    pub const BLOCK_FACTS: &str = "/v1/blocks/facts";
    pub const TXS: &str = "/v1/txs";
    pub const ACTIVITY: &str = "/v1/activity";
    pub const LOGS: &str = "/v1/logs";
    pub const HEALTH: &str = "/v1/health";
    pub const PROVE: &str = light::ROUTE;
    pub const ADMIN: &str = "/v1/admin";
    pub const EGRESS_SET: &str = "/v1/egress/set";
    pub const MODEL_ACCOUNTS: &str = "/v1/model/accounts";
    pub const SETUP: &str = "/v1/setup";
    pub const SYNC: &str = "/v1/sync";
    pub const SYNC_HOLD: &str = "/v1/sync/hold";
    pub const SNAPSHOT: &str = "/v1/snapshot";
    pub const NETWORK: &str = "/v1/network";
    pub const HALO_SELF: &str = "/v1/halo/self";
    pub const FORWARD: &str = "/v1/forward";
    pub const EGRESS_READ: &str = "/v1/egress/read";
    pub const FORK_AS: &str = "/v1/fork/as";
    pub const FORK_ADVANCE: &str = "/v1/fork/advance";
    pub const P2P: &str = "/v1/p2p";
    pub const METRICS: &str = "/metrics";
}

pub use egress_lane::shared::{Fetched, ReadAsk};

/// How a forward's far end answered its call, before any byte of the service flows.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Forwarded {
    /// The service took the connection; its bytes follow.
    Opened,
    /// The call was refused, before any connection to the service.
    Refused(Refusal),
}

impl Forwarded {
    pub fn of<T>(outcome: &std::result::Result<T, Refusal>) -> Forwarded {
        match outcome {
            Ok(_) => Forwarded::Opened,
            Err(refusal) => Forwarded::Refused(refusal.clone()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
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

impl Status {
    pub fn anchor(&self) -> Tip {
        Tip {
            height: self.height,
            id: self.tip,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Submit {
    pub frame: Vec<u8>,
    pub preconfirm: Preconfirm,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Play {
    pub body: chain_frame::frame::Body,
    pub preconfirm: Preconfirm,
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

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Admin {
    Shutdown,
    LogFilter(String),
    EgressReload,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct EgressSet {
    pub text: String,
    pub dry: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct EgressPlan {
    pub served: u64,
    pub added: u64,
    pub removed: u64,
    pub changed: u64,
    pub reach: Vec<(String, Reached)>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Found {
    pub network: String,
    pub time: u64,
    pub founder: Vec<u8>,
    pub halo: String,
    pub services: Vec<String>,
    pub picked: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct ConsentAsk {
    pub account: u64,
    pub generation: u64,
    pub expires_at: u64,
    pub key: ConsentKey,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum ConsentKey {
    Node,
    Machine,
}

pub fn compute_service(node: &[u8]) -> String {
    format!("compute-{}", hex::encode(node.get(..4).unwrap_or(node)))
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Consented {
    pub key: Vec<u8>,
    pub proof: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct CatalogAsk {
    pub after: Option<String>,
    pub limit: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct CatalogPage {
    pub offered: Vec<Offered>,
    pub next: Option<String>,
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
pub struct Join {
    pub node: String,
    pub operator: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct OnboardingAsk {
    pub after: Option<String>,
    pub limit: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct OnboardingPage {
    pub files: Vec<OnboardingFile>,
    pub next: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct OnboardingFile {
    pub path: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum SetupAsk {
    Facts,
    Found(Found),
    Accounts(AccountsAsk),
    Join(Join),
    Catalog,
    Onboarding(OnboardingAsk),
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum SetupAnswer {
    Facts {
        node: Vec<u8>,
        halo: Vec<String>,
    },
    Founded {
        node: Vec<u8>,
        machine: Option<Vec<u8>>,
    },
    Refused(String),
    Accounts(AccountsAnswer),
    Joined {
        node: Vec<u8>,
    },
    Catalog(Vec<Offered>),
    Onboarding(OnboardingPage),
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Sealed {
    pub to: [u8; 32],
    pub file: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum AccountsAsk {
    List {
        after: Option<String>,
        limit: Option<u32>,
    },
    AddKey {
        name: String,
        service: String,
        base: String,
        header: String,
        key: Sealed,
        headers: Vec<(String, String)>,
    },
    BeginLogin {
        facts: String,
    },
    FinishLogin {
        login: String,
        pasted: Sealed,
    },
    Remove {
        name: String,
    },
    Caught {
        login: String,
    },
    LocalTools {
        service: String,
        dir: Option<String>,
        manager: u64,
        agents: Vec<u64>,
    },
    Recipient,
    Held {
        after: Option<String>,
        limit: Option<u32>,
    },
    MembersAdd {
        add: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, BorshSerialize, BorshDeserialize)]
pub enum Asker {
    Operator,
    Member(u64),
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct HeldAccount {
    pub name: String,
    pub service: String,
    pub base: String,
    pub kind: String,
    pub owner: Option<u64>,
    pub needs_login: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct ListedAccount {
    pub name: String,
    pub service: String,
    pub base: String,
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum AccountsAnswer {
    Accounts {
        accounts: Vec<ListedAccount>,
        next: Option<String>,
    },
    Begun {
        login: String,
        url: String,
    },
    Added {
        name: String,
    },
    Removed {
        name: String,
    },
    LocalTools {
        service: Option<String>,
    },
    Recipient {
        recipient: [u8; 32],
    },
    Held {
        accounts: Vec<HeldAccount>,
        next: Option<String>,
        asker: Asker,
        members_add: bool,
    },
    MembersAdd {
        add: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Reached {
    Answered(u16),
    Failed(String),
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
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Outcome {
    Answered(Vec<u8>),
    Refused(Refusal),
    Moved,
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

pub mod activity {
    use abi::role::identity::AccountNumber;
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
mod tests {
    use abi::Refusal;

    use super::{Outcome, Pushed, Watch};

    #[test]
    fn the_watch_wire_keeps_the_tags_it_was_ruled_with() {
        let ask = Watch::Ask {
            id: 1,
            frame: vec![9],
        };
        assert_eq!(abi::encode(&ask), [0, 1, 0, 0, 0, 1, 0, 0, 0, 9]);
        assert_eq!(abi::encode(&Watch::Drop { id: 2 }), [1, 2, 0, 0, 0]);
        assert_eq!(abi::encode(&Outcome::Answered(vec![7])), [0, 1, 0, 0, 0, 7]);
        let refused = Outcome::Refused(Refusal::new("r", "s"));
        assert_eq!(abi::encode(&refused)[0], 1);
        assert_eq!(abi::encode(&Outcome::Moved), [2]);
        let answer = Pushed::Answer {
            id: 3,
            height: 4,
            outcome: Outcome::Moved,
        };
        assert_eq!(
            abi::encode(&answer),
            [0, 3, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0, 2]
        );
        let block = Pushed::Block {
            height: 5,
            root: abi::Root([0; 32]),
            writes: Vec::new(),
            answers: Vec::new(),
        };
        assert_eq!(abi::encode(&block)[0], 1);
    }
}
