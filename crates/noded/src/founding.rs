//! The founding file a network starts from: its validators, programs, stored blobs and limits.

use std::num::NonZeroU64;
use std::path::{Path, PathBuf};

use abi::kernel::identity::Founder;
use abi::kernel::validators::{Member, QueryPolicy};
use host::{Founding as FoundingProgram, FoundingBlob, Genesis, Limits};
use keyscheme::KeyScheme;
use serde::de::value::MapAccessDeserializer;
use serde::de::{self, MapAccess, Unexpected, Visitor};
use serde::{Deserialize, Deserializer};

use crate::Endpoint;
use crate::{Descriptor, Error, Result};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Founding {
    pub network: String,
    pub time: u64,
    pub epoch_length: NonZeroU64,
    pub block_time_ms: NonZeroU64,
    /// How many members the network admits until its validators vote another
    /// number; 16 when the file leaves it out.
    #[serde(default = "default_member_cap")]
    pub member_cap: u32,
    pub validators: Vec<Validator>,
    pub programs: Vec<Program>,
    #[serde(default)]
    pub blobs: Vec<Blob>,
    #[serde(default)]
    pub hooks: Vec<String>,
    #[serde(default)]
    pub limits: Metering,
    #[serde(default)]
    pub queries: Queries,
    #[serde(default, deserialize_with = "founder_named")]
    pub founder: Option<Founder>,
    #[serde(skip)]
    pub params: Vec<(String, Vec<u8>)>,
    #[serde(skip)]
    pub coordinators: abi::role::halo::Coordinators,
}

/// `founder` in the founding file: a hex Ed25519 key, or the scheme's name, as `KeyScheme` writes
/// it, before a `:` and the key in hex.
fn founder_named<'de, D: Deserializer<'de>>(
    file: D,
) -> std::result::Result<Option<Founder>, D::Error> {
    use serde::de::{Error as _, IntoDeserializer};
    let text = String::deserialize(file)?;
    let (scheme, key) = match text.split_once(':') {
        None => (KeyScheme::Ed25519, text.as_str()),
        Some((name, key)) => {
            let name = IntoDeserializer::<D::Error>::into_deserializer(name);
            (KeyScheme::deserialize(name)?, key)
        }
    };
    Ok(Some(Founder {
        scheme: scheme.scheme(),
        key: hex::decode(key).map_err(D::Error::custom)?,
    }))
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
    Closed,
}

impl Queries {
    fn policy(&self) -> QueryPolicy {
        match self {
            Queries::Signed => QueryPolicy::Signed,
            Queries::Open => QueryPolicy::Open,
            Queries::Closed => QueryPolicy::Closed,
        }
    }
}

/// `limits = "none"`, or a `[limits]` table that names what it does not leave to the default.
#[derive(Debug)]
pub enum Metering {
    Unlimited,
    Limited(Limited),
}

impl<'de> Deserialize<'de> for Metering {
    fn deserialize<D: Deserializer<'de>>(file: D) -> std::result::Result<Metering, D::Error> {
        file.deserialize_any(NoneOrTable)
    }
}

struct NoneOrTable;

impl<'de> Visitor<'de> for NoneOrTable {
    type Value = Metering;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("\"none\" or a table of limits")
    }

    fn visit_str<E: de::Error>(self, word: &str) -> std::result::Result<Metering, E> {
        match word {
            "none" => Ok(Metering::Unlimited),
            other => Err(E::invalid_value(Unexpected::Str(other), &self)),
        }
    }

    fn visit_map<A: MapAccess<'de>>(self, table: A) -> std::result::Result<Metering, A::Error> {
        Limited::deserialize(MapAccessDeserializer::new(table)).map(Metering::Limited)
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limited {
    pub fuel: Option<u64>,
    pub memory_bytes: Option<u64>,
    pub block_fuel: Option<u64>,
}

impl Default for Metering {
    fn default() -> Metering {
        Metering::Limited(Limited::default())
    }
}

impl Metering {
    fn limits(&self) -> Result<Option<Limits>> {
        let Metering::Limited(named) = self else {
            return Ok(None);
        };
        let own = Limits::default();
        let limits = Limits {
            fuel: named.fuel.unwrap_or(own.fuel),
            memory_bytes: named.memory_bytes.unwrap_or(own.memory_bytes),
            block_fuel: named.block_fuel.unwrap_or(own.block_fuel),
        };
        match limits.short() {
            Some((name, least)) => Err(Error::Limits { name, least }),
            None => Ok(Some(limits)),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Validator {
    pub key: String,
    pub address: Option<String>,
    pub halo: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Program {
    pub id: String,
    pub code: PathBuf,
    pub params: Option<PathBuf>,
    #[serde(default)]
    pub roles: Vec<String>,
}

/// A file the network stores from genesis, handed to the programs role under `name`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Blob {
    pub name: String,
    pub code: PathBuf,
}

#[derive(Debug, Deserialize)]
pub struct Listed {
    programs: Vec<ListedProgram>,
    #[serde(default)]
    blobs: Vec<ListedBlob>,
}

#[derive(Debug, Deserialize)]
struct ListedProgram {
    id: String,
    #[serde(default)]
    roles: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct ListedBlob {
    name: String,
}

impl Listed {
    pub fn read(path: &Path) -> Result<Listed> {
        Ok(toml::from_str(&std::fs::read_to_string(path)?)?)
    }

    pub fn names(&self, id: &str) -> bool {
        self.programs.iter().any(|program| program.id == id)
            || self.blobs.iter().any(|blob| blob.name == id)
    }

    pub fn filling(&self, role: &str) -> Option<&str> {
        let filling = |program: &&ListedProgram| program.roles.iter().any(|filled| filled == role);
        self.programs
            .iter()
            .find(filling)
            .map(|program| program.id.as_str())
    }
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
            block_time_ms: self.block_time_ms.get(),
        }
    }

    pub fn genesis(&self, base: &Path) -> Result<Genesis> {
        let limits = self.limits.limits()?;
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
        let programs = self
            .programs
            .iter()
            .zip(read_each(base, self.programs.iter().map(|program| &program.code)))
            .map(|(program, code)| {
                let given = self.params.iter().find(|(id, _)| *id == program.id);
                let params = match (given, founded(self.founder.as_ref(), program), &program.params) {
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
                    code: code?,
                    params,
                    roles: program.roles.clone(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let blobs = self
            .blobs
            .iter()
            .zip(read_each(base, self.blobs.iter().map(|blob| &blob.code)))
            .map(|(blob, bytes)| {
                Ok(FoundingBlob {
                    name: blob.name.clone(),
                    bytes: bytes?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Genesis {
            network: self.network.as_bytes().to_vec(),
            validators,
            programs,
            blobs,
            hooks: self.hooks.clone(),
            limits,
            epoch_length: self.epoch_length.get(),
            time: self.time,
            member_cap: self.member_cap,
            block_time_ms: self.block_time_ms,
            queries: self.queries.policy(),
            founder: self.founder.clone(),
        })
    }
}

fn read_each<'a>(
    base: &Path,
    files: impl Iterator<Item = &'a PathBuf>,
) -> Vec<std::io::Result<Vec<u8>>> {
    let files: Vec<PathBuf> = files.map(|file| base.join(file)).collect();
    host::one_a_core(&files, |file| crate::pack::read(file))
}

fn founded(founder: Option<&Founder>, program: &Program) -> Option<Vec<u8>> {
    let fills = program.roles.iter().any(|role| role == abi::role::IDENTITY);
    let founder = founder.filter(|_| fills)?.clone();
    Some(abi::encode(&abi::kernel::identity::Genesis {
        founder: abi::kernel::identity::Founding::Key(founder),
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
pub(crate) mod tests {
    use std::convert::Infallible;
    use std::sync::Arc;

    use abi::kernel::validators::{Limits, QueryPolicy};
    use commonware_cryptography::Signer as _;
    use commonware_runtime::tokio::{Config, Runner};
    use commonware_runtime::{Runner as _, Supervisor as _};
    use futures::StreamExt as _;
    use futures::lock::Mutex;
    use statesync::{Request, Response};

    use super::{Descriptor, Founding, Listed, halo_address, handed};
    use crate::{Error, Workspace};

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
    fn a_founding_refuses_a_key_it_would_drop_and_a_listing_reads_past_it() {
        let file = FILE
            .replace("HOOKS", "")
            .replace("ROLES", "roles = [\"egress\"]\n");
        let keyed = [
            format!("spare = 1\n{file}"),
            file.replace("halo = ", "spare = 1\nhalo = "),
            format!("{file}spare = 1\n"),
            format!("{file}[[blobs]]\nname = \"lens\"\ncode = \"lens.wasm\"\nspare = 1\n"),
            format!("{file}[limits]\nspare = 1\n"),
        ];
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("founding.toml");
        std::fs::write(&path, &file).unwrap();
        Founding::read(&path).unwrap();
        for text in keyed {
            std::fs::write(&path, &text).unwrap();
            let refused = Founding::read(&path).unwrap_err().to_string();
            assert!(refused.contains("spare"), "{refused}");
            let listed = Listed::read(&path).unwrap();
            assert_eq!(listed.filling("egress"), Some("activity"));
            assert!(listed.names("activity"));
            assert_eq!(listed.names("lens"), text.contains("lens"));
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
        let expected = abi::kernel::identity::Genesis {
            founder: abi::kernel::identity::Founding::Key(abi::kernel::identity::Founder {
                scheme: abi::Scheme::Ed25519,
                key: vec![0x11; 32],
            }),
        };
        assert_eq!(identity.programs[0].params, abi::encode(&expected));
        assert!(founded("").programs[0].params.is_empty());
        let named = |founder: &str| {
            FILE.replace("HOOKS", &format!("founder = \"{founder}\"\n"))
                .replace("ROLES", "roles = [\"identity\"]\n")
        };
        let mldsa = genesis_of(&named(&format!("ml_dsa65:{}", "22".repeat(1952))));
        let expected = abi::kernel::identity::Genesis {
            founder: abi::kernel::identity::Founding::Key(abi::kernel::identity::Founder {
                scheme: abi::Scheme::MlDsa65,
                key: vec![0x22; 1952],
            }),
        };
        assert_eq!(mldsa.programs[0].params, abi::encode(&expected));
        assert!(toml::from_str::<Founding>(&named("later:22")).is_err());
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

    const PROGRAMS: [(&str, &[u8]); 7] = [
        (abi::role::PROGRAMS, fixture_wasm::PROGRAMS),
        (abi::role::VALIDATORS, fixture_wasm::VALSET),
        (abi::role::IDENTITY, fixture_wasm::IDENTITY),
        (abi::role::BLOBS, fixture_wasm::BLOBS),
        (abi::role::AWAITS, fixture_wasm::AWAITS),
        (abi::role::HALO, fixture_wasm::HALO),
        (abi::role::ACCESS, fixture_wasm::ACCESS),
    ];

    pub(crate) fn pack(folder: &std::path::Path, network: &str, validator: &[u8]) -> Founding {
        let mut text = format!(
            "network = \"{network}\"\ntime = 1\nepoch_length = 2\nblock_time_ms = 1000\n\
             [[validators]]\nkey = \"{}\"\nhalo = \"v1:1\"\n",
            hex::encode(validator)
        );
        for (role, code) in PROGRAMS {
            std::fs::write(folder.join(role), code).unwrap();
            text.push_str(&format!(
                "[[programs]]\nid = \"{role}\"\ncode = \"{role}\"\nroles = [\"{role}\"]\n"
            ));
        }
        let mut founding: Founding = toml::from_str(&text).unwrap();
        let lanes = fixture_halo::Genesis { lanes: Vec::new() };
        founding.params = vec![
            (
                abi::role::IDENTITY.to_owned(),
                abi::encode(&Vec::<(Vec<u8>, u64)>::new()),
            ),
            (abi::role::HALO.to_owned(), abi::encode(&lanes)),
        ];
        founding
    }

    #[test]
    fn a_founding_cut_off_before_its_mark_is_founded_again_in_the_same_folder() {
        let packed = tempfile::tempdir().unwrap();
        let home = fixture_wasm::home();
        let workspace = Workspace::at(home.path());
        let cuts: [(&str, &[&str]); 3] = [
            ("first", &["network"]),
            ("second", &["network", "anchor"]),
            ("third", &["network", "anchor", "protocol"]),
        ];
        let runtime = Config::new().with_storage_directory(workspace.runtime_dir());
        Runner::new(runtime).start(|context| async move {
            let mut context = node::Steady::new(context);
            let key = workspace.identity_or_create(&mut context).unwrap();
            let founding = |network| pack(packed.path(), network, key.public_key().as_ref());
            let found = |context, network| {
                crate::run::founded(context, &workspace, founding(network), packed.path(), None)
            };
            found(context.child("cut"), "pond").await.unwrap();
            for (again, unwritten) in cuts {
                for name in unwritten {
                    std::fs::remove_file(home.path().join(name)).unwrap();
                }
                assert!(!workspace.joined());
                std::fs::write(home.path().join("source"), "https://left.example").unwrap();
                let context = context.child(again);
                found(context.child("found"), again).await.unwrap();
                assert_eq!(workspace.descriptor().unwrap().network, again);
                assert!(workspace.anchor::<statesync::Anchor>().is_ok());
                assert_eq!(workspace.source().unwrap(), None);
                assert_eq!(workspace.identity().unwrap().public_key(), key.public_key());
                let node = node::Node::open(context.child("open"), again, home.path(), 0).await;
                assert_eq!(node.unwrap().tip().unwrap().height, 0);
            }
            let refused = found(context.child("founded"), "other").await;
            assert!(refused.is_err());
            assert_eq!(workspace.descriptor().unwrap().network, "third");
        });
    }

    type Ctx = node::Steady<commonware_runtime::tokio::Context>;

    #[derive(Clone)]
    struct Source {
        node: Arc<Mutex<node::Node<Ctx>>>,
        published: Arc<statesync::Published<Ctx>>,
        holds: Arc<statesync::Holds<Ctx>>,
        followed: light::Followed,
    }

    impl statesync::Exchange for Source {
        type Error = Infallible;

        async fn exchange(&self, request: Request) -> Result<Response, Infallible> {
            let bounds = statesync::AnswerBounds::default();
            let served = statesync::serve(&self.published, &self.holds, request, bounds).await;
            Ok(statesync::anchored(served, &*self.published).await)
        }

        async fn trusted(&self) -> Result<light::Followed, Infallible> {
            Ok(self.followed.clone())
        }

        async fn hold(&self, past: Option<u64>) -> Result<statesync::Held, Infallible> {
            let above = past.is_none_or(|past| self.published.tip().height > past);
            if !above {
                return futures::future::pending().await;
            }
            let (served, hold) = statesync::held(self.published.clone(), &self.holds);
            let number = Some(hold.number());
            let head = statesync::anchored(served, &*self.published).await;
            let ending: statesync::Ending = Box::pin(async move {
                let _hold = hold;
                futures::future::pending::<()>().await
            });
            Ok(statesync::Held {
                head,
                hold: number,
                ending,
            })
        }

        fn stream_blobs(
            &self,
            ids: Vec<abi::BlobId>,
        ) -> impl futures::Stream<Item = Result<Option<Vec<u8>>, Infallible>> + Send {
            let node = self.node.clone();
            futures::stream::iter(ids).then(move |id| {
                let node = node.clone();
                async move {
                    let node = node.lock().await;
                    Ok(node.host().blob(&id, node.now()).await.unwrap())
                }
            })
        }
    }

    #[test]
    fn a_folder_whose_founding_was_cut_off_joins_a_network_that_already_runs() {
        let packed = tempfile::tempdir().unwrap();
        let kept = tempfile::tempdir().unwrap();
        let homes = [fixture_wasm::home(), fixture_wasm::home()];
        let runtime = Config::new().with_storage_directory(kept.path().join("runtime"));
        Runner::new(runtime).start(|context| async move {
            let mut context = node::Steady::new(context);
            let validator = commonware_cryptography::ed25519::PrivateKey::from_seed(1);
            let mut running = pack(packed.path(), "pond", validator.public_key().as_ref());
            running.time = 2;
            let descriptor = running.descriptor();
            let genesis = running.genesis(packed.path()).unwrap();
            let source = context.child("source");
            let founded = node::Node::found(source, "source", kept.path(), genesis).await;
            let (node, block, _) = founded.unwrap();
            let anchor = statesync::Anchor::Genesis(block);
            let trust = light::Trust {
                network: "pond".to_owned(),
                epoch_length: 2,
                epoch: 0,
                validators: vec![validator.public_key().as_ref().to_vec()],
            };
            let source = Source {
                followed: light::Followed { trust, close: None },
                published: Arc::new(statesync::Published::of(&node, Some(anchor)).unwrap()),
                node: Arc::new(Mutex::new(node)),
                holds: Arc::default(),
            };
            for (cut, home) in ["lake", "pond"].into_iter().zip(&homes) {
                let workspace = Workspace::at(home.path());
                let key = workspace.identity_or_create(&mut context).unwrap();
                let founding = pack(packed.path(), cut, key.public_key().as_ref());
                let context = context.child(cut);
                crate::run::founded(
                    context.child("cut"),
                    &workspace,
                    founding,
                    packed.path(),
                    None,
                )
                .await
                .unwrap();
                std::fs::remove_file(home.path().join("network")).unwrap();
                let joined = crate::newcomer::adopted(
                    context.child("join"),
                    &workspace,
                    &descriptor,
                    source.clone(),
                    statesync::Unplaced,
                );
                let joined = joined.await.unwrap();
                let kept = halo_node::Kept::Address("https://source.example".to_owned());
                let listed = Default::default();
                crate::newcomer::marked(&workspace, &descriptor, &kept, &listed, &joined).unwrap();
                assert_eq!(workspace.descriptor().unwrap(), descriptor);
                assert_eq!(
                    host::protocol::Recovery::read(home.path()).unwrap(),
                    *source.node.lock().await.recovery()
                );
            }
        });
    }

    #[test]
    fn a_founding_hands_over_its_founder_and_blobs_and_refuses_a_key_it_would_drop() {
        let founder = format!("founder = \"{}\"\n", "11".repeat(32));
        let file = FILE.replace("HOOKS", &founder).replace("ROLES", "");
        let stored = format!("{file}\n[[blobs]]\nname = \"lens\"\ncode = \"code.wasm\"\n");
        let genesis = genesis_of(&stored);
        assert_eq!(genesis.founder.unwrap().key, vec![0x11; 32]);
        assert_eq!(genesis.blobs[0].name, "lens");
        assert_eq!(genesis.blobs[0].bytes, b"code");
        let earlier = FILE
            .replace("HOOKS", "namespaces = [\"o\"]\n")
            .replace("ROLES", "");
        let refused = toml::from_str::<Founding>(&earlier).unwrap_err();
        assert!(refused.to_string().contains("namespaces"), "{refused}");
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
    fn a_founding_answers_any_signed_query_unless_it_opens_or_closes_them() {
        let plain = genesis_of(&FILE.replace("HOOKS", "").replace("ROLES", ""));
        assert_eq!(plain.queries, QueryPolicy::Signed);
        for (said, policy) in [("open", QueryPolicy::Open), ("closed", QueryPolicy::Closed)] {
            let hooks = format!("queries = \"{said}\"\n");
            let founded = genesis_of(&FILE.replace("HOOKS", &hooks).replace("ROLES", ""));
            assert_eq!(founded.queries, policy);
        }
    }

    #[test]
    fn a_founding_takes_the_default_limits_it_leaves_out_and_runs_without_only_where_it_says_so() {
        let file = FILE.replace("HOOKS", "").replace("ROLES", "");
        let limited = |limits: &str| file.clone() + "[limits]\n" + limits;
        assert_eq!(genesis_of(&file).limits, Some(Limits::default()));
        let unlimited = FILE
            .replace("HOOKS", "limits = \"none\"\n")
            .replace("ROLES", "");
        assert_eq!(genesis_of(&unlimited).limits, None);
        let misspelled = unlimited.replace("limits = \"none\"", "limits = \"nothing\"");
        let refused = toml::from_str::<Founding>(&misspelled).unwrap_err();
        assert!(refused.message().contains("nothing"), "{refused}");
        let named = genesis_of(&limited("fuel = 3000000000\n"));
        let expected = Limits {
            fuel: 3_000_000_000,
            ..Limits::default()
        };
        assert_eq!(named.limits, Some(expected));
        let least = Limits::LEAST.block_fuel;
        let under = limited(&format!("block_fuel = {}\n", least - 1));
        let founding: Founding = toml::from_str(&under).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let refused = founding.genesis(dir.path()).map(|genesis| genesis.limits);
        assert!(
            matches!(refused, Err(Error::Limits { name: "block_fuel", least: named }) if named == least),
            "{refused:?}"
        );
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
