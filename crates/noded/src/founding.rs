//! The founding file a network starts from: its validators, programs, views and limits.

use std::path::{Path, PathBuf};

use abi::kernel::validators::{Member, QueryPolicy};
use host::{Founding as FoundingProgram, FoundingView, Genesis, Limits};
use identity_contract::Founder;
use serde::Deserialize;

use crate::endpoint::Endpoint;
use crate::{Descriptor, Error, Result};

#[derive(Debug, Deserialize)]
pub struct Founding {
    pub network: String,
    pub time: u64,
    pub epoch_length: u64,
    pub block_time_ms: u64,
    /// How many members the network ever holds at once, 1 to 128; 16 when
    /// the file leaves it out.
    #[serde(default = "default_member_cap")]
    pub member_cap: u32,
    pub validators: Vec<Validator>,
    pub programs: Vec<Program>,
    #[serde(default)]
    pub views: Vec<View>,
    #[serde(default)]
    pub hooks: Vec<String>,
    #[serde(default)]
    pub limits: Metering,
    #[serde(default)]
    pub queries: Queries,
    #[serde(default)]
    pub namespaces: Vec<String>,
    #[serde(default)]
    pub founder: Option<String>,
    #[serde(skip)]
    pub params: Vec<(String, Vec<u8>)>,
    #[serde(skip)]
    pub coordinators: abi::role::halo::Coordinators,
}

fn default_member_cap() -> u32 {
    16
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Queries {
    #[default]
    Signed,
    Open,
}

impl Queries {
    fn policy(&self) -> QueryPolicy {
        match self {
            Queries::Signed => QueryPolicy::Signed,
            Queries::Open => QueryPolicy::Open,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct Metering {
    pub fuel: Option<u64>,
    pub memory_bytes: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct Validator {
    pub key: String,
    pub address: Option<String>,
    pub halo: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Program {
    pub id: String,
    pub code: PathBuf,
    pub params: Option<PathBuf>,
    #[serde(default)]
    pub roles: Vec<String>,
}

/// A view with no program behind it, listed by the programs role under `name`.
#[derive(Debug, Deserialize)]
pub struct View {
    pub name: String,
    pub code: PathBuf,
}

impl Founding {
    pub fn read(path: &Path) -> Result<(Founding, PathBuf)> {
        let text = std::fs::read_to_string(path)?;
        let founding: Founding = toml::from_str(&text)?;
        let base = path.parent().map(Path::to_path_buf).unwrap_or_default();
        Ok((founding, base))
    }

    pub fn seat_halo(&mut self, key: &[u8], halo: &str) -> Result<()> {
        let halo = halo_address(halo)?;
        for validator in &mut self.validators {
            let mine = hex::decode(&validator.key).is_ok_and(|named| named == key);
            if !mine {
                continue;
            }
            let named = validator.halo.get_or_insert_with(|| halo.clone());
            if *named != halo {
                return Err(Error::Address(format!(
                    "the founding file seats this node at halo {named}, not {halo}"
                )));
            }
        }
        Ok(())
    }

    pub fn descriptor(&self) -> Descriptor {
        Descriptor {
            network: self.network.clone(),
            time: self.time,
            block_time_ms: self.block_time_ms,
        }
    }

    pub fn genesis(&self, base: &Path) -> Result<Genesis> {
        let validators = self
            .validators
            .iter()
            .map(|validator| {
                let address = validator
                    .address
                    .as_deref()
                    .map(str::parse::<Endpoint>)
                    .transpose()
                    .map_err(Error::Address)?;
                let halo = validator.halo.as_deref().map(halo_address).transpose()?;
                Ok(Member {
                    key: hex::decode(&validator.key).map_err(node_home::Error::from)?,
                    address: address.as_ref().map(Endpoint::to_string),
                    halo: halo.unwrap_or_default(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let holder = self
            .founder
            .as_deref()
            .map(hex::decode)
            .transpose()
            .map_err(node_home::Error::from)?;
        let programs = self
            .programs
            .iter()
            .map(|program| {
                let given = self.params.iter().find(|(id, _)| *id == program.id);
                let params = match (given, founded(holder.as_deref(), program), &program.params) {
                    (Some((_, given)), _, _) => given.clone(),
                    (None, Some(_), Some(path)) => {
                        return Err(Error::Address(format!(
                            "program {} fills identity, whose params name the founder, and also names params {}",
                            program.id,
                            path.display()
                        )));
                    }
                    (None, Some(params), None) => params,
                    (None, None, Some(path)) => std::fs::read(base.join(path))?,
                    (None, None, None) => Vec::new(),
                };
                let halo = program.roles.iter().any(|role| role == abi::role::HALO);
                let params = match halo {
                    true => handed(params, &self.coordinators),
                    false => params,
                };
                Ok(FoundingProgram {
                    program: program.id.clone(),
                    code: std::fs::read(base.join(&program.code))?,
                    params,
                    roles: program.roles.clone(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let views = self
            .views
            .iter()
            .map(|view| {
                Ok(FoundingView {
                    name: view.name.clone(),
                    view: std::fs::read(base.join(&view.code))?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let namespaces = self
            .namespaces
            .iter()
            .map(|name| abi::kernel::programs::Namespace {
                name: name.clone(),
                holder: holder.clone(),
            })
            .collect();
        Ok(Genesis {
            network: self.network.as_bytes().to_vec(),
            validators,
            programs,
            views,
            hooks: self.hooks.clone(),
            limits: Limits {
                fuel: self.limits.fuel,
                memory_bytes: self.limits.memory_bytes,
            },
            epoch_length: self.epoch_length,
            time: self.time,
            member_cap: self.member_cap,
            queries: self.queries.policy(),
            namespaces,
        })
    }
}

fn founded(founder: Option<&[u8]>, program: &Program) -> Option<Vec<u8>> {
    let fills = program.roles.iter().any(|role| role == abi::role::IDENTITY);
    let key = founder.filter(|_| fills)?.to_vec();
    let founder = Founder {
        scheme: abi::Scheme::Ed25519,
        key,
    };
    Some(abi::encode(&identity_contract::Genesis {
        founder: identity_contract::Founding::Key(founder),
    }))
}

fn handed(mut params: Vec<u8>, coordinators: &abi::role::halo::Coordinators) -> Vec<u8> {
    if *coordinators != abi::role::halo::Coordinators::default() {
        params.extend(abi::encode(coordinators));
    }
    params
}

pub(crate) fn published(bound: std::net::SocketAddr) -> Option<String> {
    halo_address(&bound.to_string()).ok()
}

pub fn halo_address(text: &str) -> Result<String> {
    abi::carrier::valset::registered_halo(text).map_err(Error::Refused)?;
    Ok(text.to_owned())
}

#[cfg(test)]
mod tests {
    use abi::kernel::validators::QueryPolicy;

    use super::{Descriptor, Founding, halo_address, handed};
    use crate::Error;

    fn genesis_of(text: &str) -> host::Genesis {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("code.wasm"), b"code").unwrap();
        let founding: Founding = toml::from_str(text).unwrap();
        founding.genesis(dir.path()).unwrap()
    }

    fn refused_for_its_halo(outcome: crate::Result<impl std::fmt::Debug>) {
        let Err(Error::Refused(refusal)) = outcome else {
            panic!("not refused: {outcome:?}");
        };
        assert_eq!(refusal.reason, abi::reason::INVALID_INPUT);
        assert!(
            refusal.sentence.starts_with("halo: "),
            "{}",
            refusal.sentence
        );
    }

    const FILE: &str = "network = \"n\"\ntime = 0\nepoch_length = 4\nblock_time_ms = 1000\n\
         HOOKS\
         [[validators]]\nkey = \"00\"\nhalo = \"n0.example.org:1\"\n\
         [[programs]]\nid = \"activity\"\ncode = \"code.wasm\"\nROLES";

    #[test]
    fn a_network_is_founded_and_started_only_under_a_label_name() {
        let named = |network: &str| {
            Descriptor {
                network: network.into(),
                time: 0,
                block_time_ms: 1000,
            }
            .named()
        };
        assert!(named("duckpond").is_ok());
        for network in ["Dachshund", "duck pond", "duck.pond", ""] {
            let refused = named(network);
            assert!(
                matches!(refused, Err(node_home::Error::NetworkName(_))),
                "{network}"
            );
        }
    }

    #[test]
    fn a_founding_program_declares_the_roles_it_fills_or_none() {
        let filling = genesis_of(
            &FILE
                .replace("HOOKS", "")
                .replace("ROLES", "roles = [\"egress\", \"later\"]\n"),
        );
        assert_eq!(filling.programs[0].roles, ["egress", "later"]);
        let plain = genesis_of(&FILE.replace("HOOKS", "").replace("ROLES", ""));
        assert!(plain.programs[0].roles.is_empty());
    }

    #[test]
    fn a_founding_that_names_its_founder_gives_identity_alone_the_founder() {
        let founder = format!("founder = \"{}\"\n", "11".repeat(32));
        let founded =
            |roles: &str| genesis_of(&FILE.replace("HOOKS", &founder).replace("ROLES", roles));
        let identity = founded("roles = [\"identity\"]\n");
        let expected = identity_contract::Genesis {
            founder: identity_contract::Founding::Key(identity_contract::Founder {
                scheme: abi::Scheme::Ed25519,
                key: vec![0x11; 32],
            }),
        };
        assert_eq!(identity.programs[0].params, abi::encode(&expected));
        assert!(founded("").programs[0].params.is_empty());
        let unfounded = FILE
            .replace("HOOKS", "")
            .replace("ROLES", "roles = [\"identity\"]\n");
        assert!(genesis_of(&unfounded).programs[0].params.is_empty());
        let dir = tempfile::tempdir().unwrap();
        let named = FILE.replace("HOOKS", &founder).replace(
            "ROLES",
            "roles = [\"identity\"]\nparams = \"identity.params\"\n",
        );
        let founding: Founding = toml::from_str(&named).unwrap();
        let doubled = founding
            .genesis(dir.path())
            .map(|genesis| genesis.programs.len());
        assert!(matches!(doubled, Err(Error::Address(_))), "{doubled:?}");
    }

    #[test]
    fn the_founding_file_names_its_hooks_or_none() {
        let hooked = genesis_of(
            &FILE
                .replace("HOOKS", "hooks = [\"activity\"]\n")
                .replace("ROLES", ""),
        );
        assert_eq!(hooked.hooks, ["activity"]);
        let plain = genesis_of(&FILE.replace("HOOKS", "").replace("ROLES", ""));
        assert!(plain.hooks.is_empty());
    }

    #[test]
    fn a_founding_answers_only_signed_queries_unless_it_opens_them() {
        let plain = genesis_of(&FILE.replace("HOOKS", "").replace("ROLES", ""));
        assert_eq!(plain.queries, QueryPolicy::Signed);
        let open = genesis_of(
            &FILE
                .replace("HOOKS", "queries = \"open\"\n")
                .replace("ROLES", ""),
        );
        assert_eq!(open.queries, QueryPolicy::Open);
    }

    #[test]
    fn a_socket_is_not_automatically_a_published_address() {
        for bind in ["0.0.0.0:9100", "127.0.0.1:9100", "[::]:9100", "[::1]:9100"] {
            assert_eq!(super::published(bind.parse().unwrap()), None);
        }
        let address = "198.51.100.7:9100";
        assert_eq!(
            super::published(address.parse().unwrap()).as_deref(),
            Some(address)
        );
    }

    #[test]
    fn an_absent_registration_is_not_a_supplied_empty_address() {
        let file = FILE.replace("HOOKS", "").replace("ROLES", "");
        let absent = file.replace("halo = \"n0.example.org:1\"\n", "");
        let genesis = genesis_of(&absent);
        assert!(genesis.validators[0].halo.is_empty());
        let empty: Founding = toml::from_str(&file.replace("n0.example.org:1", "")).unwrap();
        let dir = tempfile::tempdir().unwrap();
        refused_for_its_halo(empty.genesis(dir.path()).map(|genesis| genesis.validators));
    }

    #[test]
    fn a_library_caller_registers_only_a_halo_address_other_members_dial() {
        assert_eq!(
            halo_address("n0.example.org:9100").unwrap(),
            "n0.example.org:9100"
        );
        for unregistrable in [
            "127.0.0.1:9100",
            "0.0.0.0:9100",
            "[::1]:9100",
            "localhost:9100",
        ] {
            refused_for_its_halo(halo_address(unregistrable));
            let dir = tempfile::tempdir().unwrap();
            let file = FILE
                .replace("HOOKS", "")
                .replace("ROLES", "")
                .replace("n0.example.org:1", unregistrable);
            let founding: Founding = toml::from_str(&file).unwrap();
            refused_for_its_halo(
                founding
                    .genesis(dir.path())
                    .map(|genesis| genesis.validators),
            );
            let mut unseated: Founding =
                toml::from_str(&file.replace(&format!("halo = \"{unregistrable}\"\n"), ""))
                    .unwrap();
            refused_for_its_halo(unseated.seat_halo(&[0], unregistrable));
        }
    }

    #[test]
    fn the_halo_program_is_handed_the_coordinators_its_founders_node_held_and_no_others() {
        let held = abi::role::halo::Coordinators {
            sequence: 3,
            list: vec![abi::role::halo::Coordinator {
                key: vec![7; 32],
                at: "coordinator.example:9100".into(),
            }],
        };
        let handed_over = handed(vec![1, 2], &held);
        assert_eq!(handed_over, [vec![1, 2], abi::encode(&held)].concat());
        let none = abi::role::halo::Coordinators::default();
        assert_eq!(handed(vec![1, 2], &none), vec![1, 2]);
    }
}
