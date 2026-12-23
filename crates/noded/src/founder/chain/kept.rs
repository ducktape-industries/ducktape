//! An open founding as the workspace keeps it, in types of its own. Layout 2 names no language. Layout 1
//! names no scheme for the founder's key either, always Ed25519 then, and has two forms on disks: the
//! older starts with its network's name, the newer with four zeros where that name's length would be.
use std::io::{Read, Result};

use abi::founding::{Details, Found, Key, ModelAccount, Named};
use abi::{Refusal, Scheme};
use borsh::{BorshDeserialize, BorshSerialize};
use stored::Stored;

use super::{Record, Recorded};

const NO_NETWORK_NAME: u32 = 0;

#[derive(BorshSerialize, BorshDeserialize)]
pub(super) struct KeptFounding {
    folder: String,
    input: Input,
}

#[derive(BorshSerialize, BorshDeserialize)]
enum Input {
    Found(KeptFound),
    Build {
        details: KeptDetails,
        key: KeptKey,
    },
    Opened {
        named: KeptNamed,
        languages: Vec<String>,
        key: KeptKey,
    },
}

#[derive(BorshSerialize, BorshDeserialize)]
struct KeptFound {
    network: String,
    founded: u64,
    founder: Vec<u8>,
    halo: String,
    picked: Vec<String>,
    params: Vec<(String, Vec<u8>)>,
}

#[derive(BorshSerialize, BorshDeserialize)]
struct KeptDetails {
    level: u32,
    network: String,
    name: String,
    model: String,
    account: KeptAccount,
    others: Vec<KeptAccount>,
}

#[derive(BorshSerialize, BorshDeserialize)]
struct KeptAccount {
    provider: String,
    name: String,
    base: String,
    kind: String,
    sealed: Vec<u8>,
}

#[derive(BorshSerialize, BorshDeserialize)]
struct KeptKey {
    founded: u64,
    scheme: Scheme,
    founder: Vec<u8>,
}

#[derive(BorshSerialize, BorshDeserialize)]
struct KeptNamed {
    level: u32,
    network: String,
    name: String,
}

impl Stored for KeptFounding {
    const RECORD: &'static str = "the workspace's open founding";
    const LAYOUT: u32 = 3;

    fn older(layout: u32, body: &[u8]) -> Option<std::result::Result<Self, Refusal>> {
        let second = match layout {
            1 => abi::decode::<Layout1>(body).map(Layout2::from),
            2 => abi::decode::<Layout2>(body),
            _ => return None,
        };
        Some(second.map(KeptFounding::from))
    }
}

#[derive(BorshDeserialize)]
struct Layout2 {
    folder: String,
    input: Input2,
}

#[derive(BorshDeserialize)]
enum Input2 {
    Found(KeptFound),
    Build { details: KeptDetails, key: KeptKey },
    Opened { named: KeptNamed, key: KeptKey },
}

struct Layout1 {
    folder: String,
    input: Input1,
}

#[derive(BorshDeserialize)]
enum Input1 {
    Found(KeptFound),
    Build { details: KeptDetails, key: Key1 },
    Opened { named: KeptNamed, key: Key1 },
}

#[derive(BorshDeserialize)]
struct Key1 {
    founded: u64,
    founder: Vec<u8>,
}

impl BorshDeserialize for Layout1 {
    fn deserialize_reader<R: Read>(reader: &mut R) -> Result<Self> {
        let name = u32::deserialize_reader(reader)?;
        if name == NO_NETWORK_NAME {
            let (folder, input) = <(String, Input1)>::deserialize_reader(reader)?;
            return Ok(Layout1 { folder, input });
        }
        let name = name.to_le_bytes();
        let mut whole = name.as_slice().chain(reader);
        let (found, folder) = <(KeptFound, String)>::deserialize_reader(&mut whole)?;
        Ok(Layout1 {
            folder,
            input: Input1::Found(found),
        })
    }
}

impl From<Layout1> for Layout2 {
    fn from(first: Layout1) -> Layout2 {
        let input = match first.input {
            Input1::Found(found) => Input2::Found(found),
            Input1::Build { details, key } => Input2::Build {
                details,
                key: key.into(),
            },
            Input1::Opened { named, key } => Input2::Opened {
                named,
                key: key.into(),
            },
        };
        Layout2 {
            folder: first.folder,
            input,
        }
    }
}

impl From<Layout2> for KeptFounding {
    fn from(second: Layout2) -> KeptFounding {
        let input = match second.input {
            Input2::Found(found) => Input::Found(found),
            Input2::Build { details, key } => Input::Build { details, key },
            Input2::Opened { named, key } => Input::Opened {
                named,
                languages: Vec::new(),
                key,
            },
        };
        KeptFounding {
            folder: second.folder,
            input,
        }
    }
}

impl From<Key1> for KeptKey {
    fn from(Key1 { founded, founder }: Key1) -> KeptKey {
        KeptKey {
            founded,
            scheme: Scheme::Ed25519,
            founder,
        }
    }
}

impl From<Record> for KeptFounding {
    fn from(record: Record) -> KeptFounding {
        let input = match record.input {
            Recorded::Found(found) => Input::Found(found.into()),
            Recorded::Build { details, key } => Input::Build {
                details: details.into(),
                key: key.into(),
            },
            Recorded::Opened {
                named,
                languages,
                key,
            } => Input::Opened {
                named: named.into(),
                languages,
                key: key.into(),
            },
        };
        KeptFounding {
            folder: record.folder,
            input,
        }
    }
}

impl From<KeptFounding> for Record {
    fn from(kept: KeptFounding) -> Record {
        let input = match kept.input {
            Input::Found(found) => Recorded::Found(found.into()),
            Input::Build { details, key } => Recorded::Build {
                details: details.into(),
                key: key.into(),
            },
            Input::Opened {
                named,
                languages,
                key,
            } => Recorded::Opened {
                named: named.into(),
                languages,
                key: key.into(),
            },
        };
        Record {
            folder: kept.folder,
            input,
        }
    }
}

impl From<Found> for KeptFound {
    fn from(found: Found) -> KeptFound {
        let Found {
            network,
            founded,
            founder,
            halo,
            picked,
            params,
        } = found;
        KeptFound {
            network,
            founded,
            founder,
            halo,
            picked,
            params,
        }
    }
}

impl From<KeptFound> for Found {
    fn from(kept: KeptFound) -> Found {
        Found {
            network: kept.network,
            founded: kept.founded,
            founder: kept.founder,
            halo: kept.halo,
            picked: kept.picked,
            params: kept.params,
        }
    }
}

impl From<Details> for KeptDetails {
    fn from(details: Details) -> KeptDetails {
        let Details {
            level,
            network,
            name,
            model,
            account,
            others,
        } = details;
        KeptDetails {
            level,
            network,
            name,
            model,
            account: account.into(),
            others: others.into_iter().map(KeptAccount::from).collect(),
        }
    }
}

impl From<KeptDetails> for Details {
    fn from(kept: KeptDetails) -> Details {
        Details {
            level: kept.level,
            network: kept.network,
            name: kept.name,
            model: kept.model,
            account: kept.account.into(),
            others: kept.others.into_iter().map(ModelAccount::from).collect(),
        }
    }
}

impl From<ModelAccount> for KeptAccount {
    fn from(account: ModelAccount) -> KeptAccount {
        let ModelAccount {
            provider,
            name,
            base,
            kind,
            sealed,
        } = account;
        KeptAccount {
            provider,
            name,
            base,
            kind,
            sealed,
        }
    }
}

impl From<KeptAccount> for ModelAccount {
    fn from(kept: KeptAccount) -> ModelAccount {
        ModelAccount {
            provider: kept.provider,
            name: kept.name,
            base: kept.base,
            kind: kept.kind,
            sealed: kept.sealed,
        }
    }
}

impl From<Key> for KeptKey {
    fn from(key: Key) -> KeptKey {
        let Key {
            founded,
            scheme,
            founder,
        } = key;
        KeptKey {
            founded,
            scheme,
            founder,
        }
    }
}

impl From<KeptKey> for Key {
    fn from(kept: KeptKey) -> Key {
        Key {
            founded: kept.founded,
            scheme: kept.scheme,
            founder: kept.founder,
        }
    }
}

impl From<Named> for KeptNamed {
    fn from(named: Named) -> KeptNamed {
        let Named {
            level,
            network,
            name,
        } = named;
        KeptNamed {
            level,
            network,
            name,
        }
    }
}

impl From<KeptNamed> for Named {
    fn from(kept: KeptNamed) -> Named {
        Named {
            level: kept.level,
            network: kept.network,
            name: kept.name,
        }
    }
}
