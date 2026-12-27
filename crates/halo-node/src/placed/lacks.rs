//! Why this computer can do none of a grant, told to the network's halo program, whose refusal of a
//! placement repeats it, in the op the interface its live code carries names.
use abi::role;
use abi::role::halo::Capability;
use borsh_json::Interface;
use node_client::Client;
use serde_json::json;

use super::run::Served;

pub(super) type Lacked = Vec<(Capability, String)>;

pub(super) enum Unsaid {
    Untaken,
    Unread(String),
}

pub(super) async fn told(
    served: &Served,
    node: &Client,
    lacked: &Lacked,
) -> Result<(String, Vec<u8>), Unsaid> {
    let unread = |why: node_client::Error| Unsaid::Unread(why.to_string());
    let status = node.status().await.map_err(unread)?;
    let program = (status.roles.bound(role::HALO))
        .map_err(|refusal| Unsaid::Unread(refusal.sentence))?
        .to_owned();
    let programs = node.programs().await.map_err(unread)?;
    let absent = || Unsaid::Unread(format!("the node holds no code of {program}"));
    let code = programs.get(&program).ok_or_else(absent)?;
    let module = (served.blob_unless_away(node, *code).await)
        .map_err(|refusal| Unsaid::Unread(refusal.sentence))?
        .ok_or_else(absent)?;
    let section = schema(&module.body).ok_or(Unsaid::Untaken)?;
    let interface =
        Interface::read(section).map_err(|unreadable| Unsaid::Unread(unreadable.to_string()))?;
    let op = op(&interface, lacked).ok_or(Unsaid::Untaken)?;
    Ok((program, op))
}

fn op(interface: &Interface, lacked: &Lacked) -> Option<Vec<u8>> {
    let grants: Vec<(&str, &str)> = lacked
        .iter()
        .map(|(grant, why)| (grant.as_str(), why.as_str()))
        .collect();
    let op = json!({ "lacks": { "grants": grants } });
    interface.encode_op(&op).ok()
}

fn schema(module: &[u8]) -> Option<&[u8]> {
    wasmparser::Parser::new(0)
        .parse_all(module)
        .filter_map(Result::ok)
        .find_map(|payload| match payload {
            wasmparser::Payload::CustomSection(custom) if custom.name() == borsh_json::SECTION => {
                Some(custom.data())
            }
            _ => None,
        })
}

#[cfg(test)]
mod tests {
    use abi::role::halo::Capability;
    use borsh_json::Interface;

    use super::op;

    #[derive(borsh::BorshSchema)]
    #[allow(dead_code)]
    struct Newer {
        op: Reasoned,
        query: u8,
        reply: u8,
    }

    #[derive(Debug, PartialEq, borsh::BorshSchema, borsh::BorshDeserialize)]
    enum Reasoned {
        Placers,
        Lacks { grants: Vec<(Capability, String)> },
    }

    #[derive(borsh::BorshSchema)]
    #[allow(dead_code)]
    struct Older {
        op: Unreasoned,
        query: u8,
        reply: u8,
    }

    #[derive(borsh::BorshSchema)]
    #[allow(dead_code)]
    enum Unreasoned {
        Placers,
    }

    fn interface<T: borsh::BorshSchema>() -> Interface {
        let schema = borsh::schema::BorshSchemaContainer::for_type::<T>();
        Interface::read(&abi::encode(&schema)).unwrap()
    }

    #[test]
    fn a_reason_reads_in_the_op_the_halo_program_names_and_an_older_program_is_told_none() {
        let lacked = vec![(Capability::Process, "its kernel is older than 6.12".into())];
        let told = op(&interface::<Newer>(), &lacked).unwrap();
        let read: Reasoned = abi::decode(&told).unwrap();
        assert_eq!(
            read,
            Reasoned::Lacks {
                grants: lacked.clone()
            }
        );
        assert_eq!(op(&interface::<Older>(), &lacked), None);
    }
}
