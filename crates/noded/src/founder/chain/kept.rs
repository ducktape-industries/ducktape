//! An open founding as the workspace keeps it, in types of its own. The first layout has two
//! forms on disks: the older starts with its network's name, the newer with four zeros where that
//! name's length would be. This record's reader is the one place that tells them apart.
use std::io::{Read, Result, Write};

use abi::founding::{Details, Found, Key, ModelAccount, Named};
use borsh::{BorshDeserialize, BorshSerialize};
use stored::Stored;

use super::{Record, Recorded};

const NO_NETWORK_NAME: u32 = 0;

pub(super) struct KeptFounding {
    folder: String,
    input: Input,
}

#[derive(BorshSerialize, BorshDeserialize)]
enum Input {
    Found(KeptFound),
    Build { details: KeptDetails, key: KeptKey },
    Opened { named: KeptNamed, key: KeptKey },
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
}

impl BorshSerialize for KeptFounding {
    fn serialize<W: Write>(&self, writer: &mut W) -> Result<()> {
        NO_NETWORK_NAME.serialize(writer)?;
        self.folder.serialize(writer)?;
        self.input.serialize(writer)
    }
}

impl BorshDeserialize for KeptFounding {
    fn deserialize_reader<R: Read>(reader: &mut R) -> Result<Self> {
        let name = u32::deserialize_reader(reader)?;
        if name == NO_NETWORK_NAME {
            let (folder, input) = <(String, Input)>::deserialize_reader(reader)?;
            return Ok(KeptFounding { folder, input });
        }
        let name = name.to_le_bytes();
        let mut whole = name.as_slice().chain(reader);
        let (found, folder) = <(KeptFound, String)>::deserialize_reader(&mut whole)?;
        Ok(KeptFounding {
            folder,
            input: Input::Found(found),
        })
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
            Recorded::Opened { named, key } => Input::Opened {
                named: named.into(),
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
            Input::Opened { named, key } => Recorded::Opened {
                named: named.into(),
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
    fn from(Key { founded, founder }: Key) -> KeptKey {
        KeptKey { founded, founder }
    }
}

impl From<KeptKey> for Key {
    fn from(KeptKey { founded, founder }: KeptKey) -> Key {
        Key { founded, founder }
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
