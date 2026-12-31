//! What `$carrier` has no word for, said to the network's halo program in the op the interface its
//! live code carries names: why this computer can do none of a grant, the most of it that its halo can
//! hold what it starts to, whose it is by an invite, and what it finds in a log it is asked for.
//! A network whose halo program reads no such op, or tells this key none, is told nothing.
use abi::role;
use abi::role::halo::{Capability, LogLines, Share};
use node_client::Client;
use node_home::Invited;
use program_client::asks::halo as asks;
use serde_json::{Value, json};

use super::run::{Served, Unlanded};
use super::telling::Untaken;

pub(super) type Lacked = Vec<(Capability, String)>;

pub(super) enum Unsaid {
    /// The halo program that runs reads no such op, or lets no computer it does not know read
    /// which it takes, as one from before invites said whose a computer is does.
    Untaken(String),
    /// What the halo program reads could not be read now.
    Unread(String),
    Unlanded(Unlanded),
}

impl From<node_client::Error> for Unsaid {
    fn from(error: node_client::Error) -> Unsaid {
        Unsaid::Unread(error.to_string())
    }
}

impl From<Unsaid> for Untaken {
    fn from(unsaid: Unsaid) -> Untaken {
        match unsaid {
            Unsaid::Untaken(why) => Untaken::VersionBelow(why),
            Unsaid::Unread(_) => Untaken::NodeAway,
            Unsaid::Unlanded(unlanded) => unlanded.refusal().into(),
        }
    }
}

impl From<program_client::Error> for Unsaid {
    fn from(error: program_client::Error) -> Unsaid {
        match error {
            program_client::Error::NoSchema(_) | program_client::Error::Unlisted(_) => {
                Unsaid::Untaken(error.to_string())
            }
            program_client::Error::Said(why) => Unsaid::Unread(why),
            program_client::Error::Client(error) => error.into(),
        }
    }
}

pub(super) fn lacks(lacked: &Lacked) -> Value {
    let grants: Vec<(&str, &str)> = lacked
        .iter()
        .map(|(grant, why)| (grant.as_str(), why.as_str()))
        .collect();
    asks::lacks(grants)
}

pub(super) fn lends(most: &Share) -> Value {
    asks::lends(most.cpu, most.memory, most.disk)
}

pub(crate) fn register_invited(name: &str, invited: &Invited) -> Value {
    asks::register_invited(name, &invited.invite, &invited.proof)
}

pub(super) fn log_read(ask: u64, read: &Result<LogLines, String>) -> Value {
    let read = match read {
        Ok(LogLines { text, older }) => json!({ "ok": { "text": text, "older": older } }),
        Err(why) => json!({ "err": why }),
    };
    asks::log_read(ask, read)
}

pub(super) async fn said(served: &Served, node: &Client, op: &Value) -> Result<(), Unsaid> {
    let status = node.status().await?;
    let program =
        (status.roles.bound(role::HALO)).map_err(|refusal| Unsaid::Unread(refusal.sentence))?;
    let interface = program_client::of_role(&served.home, node, &status, role::HALO).await?;
    let op = interface
        .encode_op(op)
        .map_err(|fault| Unsaid::Untaken(fault.to_string()))?;
    let landed = served.land(node, program, op).await;
    landed.map(drop).map_err(Unsaid::Unlanded)
}

#[cfg(test)]
mod tests {
    use abi::open::Open;
    use abi::role::halo::{Capability, LogLines, Share};
    use borsh_json::Interface;
    use node_home::Invited;

    use super::{Unsaid, lacks, lends, log_read, register_invited};
    use crate::placed::state::Moved;
    use crate::placed::telling::Telling;

    #[derive(borsh::BorshSchema)]
    #[allow(dead_code)]
    struct Newer {
        op: Told,
        query: u8,
        reply: u8,
    }

    #[derive(Debug, PartialEq, borsh::BorshSchema, borsh::BorshDeserialize)]
    enum Told {
        Placers,
        Lacks {
            grants: Vec<(Capability, String)>,
        },
        RegisterInvited {
            name: String,
            invite: Vec<u8>,
            proof: Vec<u8>,
        },
        Lends {
            most: Open<Share>,
        },
        LogRead {
            ask: u64,
            read: Result<Open<LogLines>, String>,
        },
    }

    #[derive(borsh::BorshSchema)]
    #[allow(dead_code)]
    struct Older {
        op: Untold,
        query: u8,
        reply: u8,
    }

    #[derive(borsh::BorshSchema)]
    #[allow(dead_code)]
    enum Untold {
        Placers,
    }

    fn interface<T: borsh::BorshSchema>() -> Interface {
        let schema = borsh::schema::BorshSchemaContainer::for_type::<T>();
        Interface::read(&abi::encode(&schema)).unwrap()
    }

    fn read(op: &serde_json::Value) -> Told {
        abi::decode(&interface::<Newer>().encode_op(op).unwrap()).unwrap()
    }

    #[test]
    fn each_op_reads_as_the_halo_program_names_it_and_an_older_program_is_told_none() {
        let grants = vec![(Capability::Process, "its kernel is older than 6.12".into())];
        let reasons = lacks(&grants);
        assert_eq!(read(&reasons), Told::Lacks { grants });
        let invited = Invited {
            invite: abi::hex(&[9; 32]),
            proof: abi::hex(&[7; 64]),
        };
        let register = register_invited("shed", &invited);
        assert_eq!(
            read(&register),
            Told::RegisterInvited {
                name: "shed".into(),
                invite: vec![9; 32],
                proof: vec![7; 64],
            }
        );
        let most = Share {
            cpu: Some(2400),
            memory: Some(u64::MAX),
            disk: None,
        };
        let shares = lends(&most);
        let most = Open::of(&most);
        assert_eq!(read(&shares), Told::Lends { most });
        let lines = LogLines {
            text: "0 2026-12-31T00:00:00Z 7 program asked\n".to_owned(),
            older: Some(3),
        };
        let found = Ok(Open::of(&lines));
        let answered = log_read(40, &Ok(lines));
        assert_eq!(
            read(&answered),
            Told::LogRead {
                ask: 40,
                read: found
            }
        );
        let why = "this computer keeps no log of it".to_owned();
        let refused = log_read(41, &Err(why.clone()));
        let read_none = Told::LogRead {
            ask: 41,
            read: Err(why),
        };
        assert_eq!(read(&refused), read_none);
        for op in [reasons, register, shares, answered, refused] {
            assert!(interface::<Older>().encode_op(&op).is_err());
        }
    }

    #[test]
    fn what_a_computer_can_lend_is_told_again_once_the_halo_program_reads_it() {
        let halo = Some("halo");
        let mut lending = Telling::new();
        let untaken = Unsaid::Untaken("halo has no op lends".to_owned());
        assert!(lending.answered(1, Err(untaken.into())).is_some());
        lending.moved(&Moved::Placements(2), halo);
        assert!(!lending.due(2));
        lending.moved(&Moved::Codes(vec!["halo".to_owned()]), halo);
        assert!(lending.due(3));
        let unread = Unsaid::Unread("the node did not say what it runs".to_owned());
        assert!(lending.answered(3, Err(unread.into())).is_none());
        assert!(lending.due(4));
        assert!(lending.answered(4, Ok(())).is_none());
        assert!(!lending.due(5));
    }

    #[test]
    fn a_code_that_could_not_be_read_is_not_taken_for_one_that_reads_no_such_op() {
        use program_client::Error::{NoSchema, Said, Unlisted};
        let absent = Said("the node holds no code for program halo".to_owned());
        assert!(matches!(Unsaid::from(absent), Unsaid::Unread(_)));
        let bare = NoSchema("program halo's code carries no schema".to_owned());
        assert!(matches!(Unsaid::from(bare), Unsaid::Untaken(_)));
        let untold = Unlisted("halo".to_owned());
        assert!(matches!(Unsaid::from(untold), Unsaid::Untaken(_)));
    }
}
