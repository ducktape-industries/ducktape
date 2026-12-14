//! Who a halo node seats: the members, validators and halo-cleared keys the chain names,
//! read through a client.

use abi::carrier::{self, valset};
use abi::chain::Layer;
use abi::kernel::validators::Member;
use abi::{Refusal, reason};
use chain_frame::frame::Frame;
use commonware_codec::DecodeExt as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use halo::{Lane, Seat};

use crate::endpoint::{Endpoint, Scheme};
use crate::wire::Status;
use crate::{Client, Error, Result};

pub struct Seating {
    pub seats: Vec<Seat>,
    pub lanes: Vec<Lane>,
}

pub fn roles_the_seating_reads() -> [&'static str; 2] {
    let members = carrier::Read::Valset(valset::Read::Members);
    let lanes = carrier::Read::Halo(carrier::halo::Read::Lanes);
    [members.role(), lanes.role()]
}

pub async fn seating(client: &Client, key: &PrivateKey, status: &Status) -> Result<Seating> {
    let ask = |program: &str, query: Vec<u8>| {
        Frame::sign_query(
            key,
            status.network.as_bytes(),
            status.anchor(),
            program,
            query,
        )
        .encode()
    };
    let read = async |read: valset::Read| {
        let asked = abi::encode(&carrier::Read::Valset(read));
        let answer = client
            .query(Layer::Confirmed, ask(carrier::PROGRAM, asked))
            .await?;
        valset_answer(&answer)
    };
    let valset::Answer::Members(members) = read(valset::Read::Members).await? else {
        return Err(corrupt(
            "the validators program answered Members with another answer".into(),
        ));
    };
    let valset::Answer::Validators(validators) = read(valset::Read::Validators).await? else {
        return Err(corrupt(
            "the validators program answered Validators with another answer".into(),
        ));
    };
    let valset::Answer::HaloCleared(cleared) = read(valset::Read::HaloCleared).await? else {
        return Err(corrupt(
            "the validators program answered HaloCleared with another answer".into(),
        ));
    };
    let lanes = carrier::Read::Halo(carrier::halo::Read::Lanes);
    let lanes = client
        .query(Layer::Confirmed, ask(carrier::PROGRAM, abi::encode(&lanes)))
        .await?;
    let carrier::Answer::Halo(carrier::halo::Answer::Lanes(lanes)) =
        abi::decode(&lanes).map_err(Error::Decode)?
    else {
        return Err(corrupt(
            "the halo program answered Lanes with another reply".into(),
        ));
    };
    Ok(Seating {
        seats: seats(&members, &validators, &cleared),
        lanes,
    })
}

pub fn seats<'a>(
    members: impl IntoIterator<Item = &'a Member>,
    validators: &[Vec<u8>],
    cleared: &[Vec<u8>],
) -> Vec<Seat> {
    members
        .into_iter()
        .filter_map(|member| {
            let key = PublicKey::decode(member.key.as_slice()).ok()?;
            let validator = validators.contains(&member.key);
            let dialed_directly = !cleared.contains(&member.key);
            Some(Seat {
                key,
                halo: dialed_directly.then(|| member.halo.clone()),
                https: relay_address(member.address.as_deref()),
                validator,
            })
        })
        .collect()
}

fn relay_address(address: Option<&str>) -> Option<String> {
    let endpoint: Endpoint = address?.parse().ok()?;
    let web = matches!(endpoint.scheme, Scheme::Ws | Scheme::Wss);
    web.then(|| endpoint.to_string())
}

pub fn valset_answer(answer: &[u8]) -> Result<valset::Answer> {
    match abi::decode(answer).map_err(Error::Decode)? {
        carrier::Answer::Valset(answer) => Ok(answer),
        _ => Err(corrupt(
            "the validators role answered with another role's answer".into(),
        )),
    }
}

fn corrupt(sentence: String) -> Error {
    Error::Decode(Refusal::new(reason::PROTOCOL, sentence))
}

#[cfg(test)]
mod tests {
    use abi::carrier::{self, valset};
    use abi::kernel::validators::Member;
    use commonware_cryptography::Signer as _;
    use commonware_cryptography::ed25519::PrivateKey;

    use super::{relay_address, seats, valset_answer};

    #[test]
    fn a_member_that_cleared_its_halo_address_is_seated_with_none() {
        let member = |seed: u64| Member {
            key: PrivateKey::from_seed(seed).public_key().as_ref().to_vec(),
            address: None,
            halo: format!("member-{seed}.example:9100"),
        };
        let members = [member(1), member(2)];
        let cleared = [members[1].key.clone()];
        let seated = seats(&members, &[], &cleared);
        assert_eq!(seated[0].halo.as_deref(), Some("member-1.example:9100"));
        assert_eq!(seated[1].halo, None);
        assert!(
            seats(&members, &[], &[])
                .iter()
                .all(|seat| seat.halo.is_some())
        );
    }

    #[test]
    fn a_valset_answer_is_the_validators_role_s_and_no_other() {
        let cleared = valset::Answer::HaloCleared(vec![vec![7]]);
        let answered = abi::encode(&carrier::Answer::Valset(cleared.clone()));
        assert_eq!(valset_answer(&answered).unwrap(), cleared);
        let other = carrier::Answer::Identity(carrier::identity::Answer::Account(None));
        assert!(valset_answer(&abi::encode(&other)).is_err());
        assert!(valset_answer(&[0xff]).is_err());
    }

    #[test]
    fn a_member_is_relayed_through_its_address_only_when_that_is_a_websocket() {
        let relayed = |address: Option<&str>| relay_address(address);
        assert_eq!(
            relayed(Some("wss://node.example")).as_deref(),
            Some("wss://node.example:443")
        );
        assert_eq!(
            relayed(Some("ws://localhost:8844")).as_deref(),
            Some("ws://localhost:8844")
        );
        assert_eq!(relayed(Some("tcp://node.example:9000")), None);
        assert_eq!(relayed(Some("tls://node.example:9443")), None);
        assert_eq!(relayed(Some("not an address")), None);
        assert_eq!(relayed(None), None);
    }
}
