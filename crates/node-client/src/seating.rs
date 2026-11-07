//! Who a halo node seats: the members, validators and halo-cleared keys the chain names,
//! read through a client.

use abi::chain::Layer;
use abi::role::validators::Member;
use abi::role::{self, validators};
use abi::{ProgramId, Refusal, reason};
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

pub async fn seating(client: &Client, key: &PrivateKey, status: &Status) -> Result<Seating> {
    let ask = |program: &ProgramId, query: Vec<u8>| {
        Frame::sign_query(
            key,
            status.network.as_bytes(),
            status.anchor(),
            program,
            query,
        )
        .encode()
    };
    let named = |name: &str| status.roles.bound(name).cloned().map_err(Error::Refused);
    let valset = named(role::VALIDATORS)?;
    let members = client
        .query(
            Layer::Confirmed,
            ask(&valset, abi::encode(&validators::Query::Members)),
        )
        .await?;
    let validators::Reply::Members(members) = abi::decode(&members).map_err(Error::Decode)? else {
        return Err(corrupt(
            "the validators program answered Members with another reply".into(),
        ));
    };
    let validators = client
        .query(
            Layer::Confirmed,
            ask(&valset, abi::encode(&validators::Query::Validators)),
        )
        .await?;
    let validators::Reply::Validators(validators) =
        abi::decode(&validators).map_err(Error::Decode)?
    else {
        return Err(corrupt(
            "the validators program answered Validators with another reply".into(),
        ));
    };
    let cleared = client
        .query(
            Layer::Confirmed,
            ask(&valset, abi::encode(&validators::Query::HaloCleared)),
        )
        .await;
    let cleared = match cleared {
        Ok(answer) => Ok(answer),
        Err(Error::Refused(refusal)) => Err(refusal),
        Err(error) => return Err(error),
    };
    let cleared = halo_cleared(cleared)?;
    let halo = named(role::HALO)?;
    let lanes = client
        .query(
            Layer::Confirmed,
            ask(&halo, abi::encode(&abi::role::halo::Query::Lanes)),
        )
        .await?;
    let abi::role::halo::Reply::Lanes(lanes) = abi::decode(&lanes).map_err(Error::Decode)? else {
        return Err(corrupt(
            "the halo program answered Lanes with another reply".into(),
        ));
    };
    Ok(Seating {
        seats: seats(&members, &validators, &cleared),
        lanes,
    })
}

pub fn seats(members: &[Member], validators: &[Vec<u8>], cleared: &[Vec<u8>]) -> Vec<Seat> {
    members
        .iter()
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

pub fn halo_cleared(answer: std::result::Result<Vec<u8>, abi::Refusal>) -> Result<Vec<Vec<u8>>> {
    let answer = match answer {
        Ok(answer) => answer,
        Err(refusal) => return halo_cleared_refused(refusal),
    };
    let validators::Reply::HaloCleared(cleared) = abi::decode(&answer).map_err(|refusal| {
        corrupt(format!(
            "the HaloCleared answer does not decode: {}",
            refusal.sentence
        ))
    })?
    else {
        return Err(corrupt(
            "the validators program answered HaloCleared with another reply".into(),
        ));
    };
    Ok(cleared)
}

fn halo_cleared_refused(refusal: abi::Refusal) -> Result<Vec<Vec<u8>>> {
    let valset_predates_the_query = refusal.reason == abi::reason::INVALID_INPUT;
    match valset_predates_the_query {
        true => Ok(Vec::new()),
        false => Err(corrupt(format!(
            "the validators program refused HaloCleared: {refusal}"
        ))),
    }
}

fn corrupt(sentence: String) -> Error {
    Error::Decode(Refusal::new(reason::PROTOCOL, sentence))
}

#[cfg(test)]
mod tests {
    use abi::role::validators::{self, Member};
    use commonware_cryptography::Signer as _;
    use commonware_cryptography::ed25519::PrivateKey;

    use super::{halo_cleared, relay_address, seats};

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
    fn a_validators_program_that_predates_halo_cleared_clears_no_one() {
        let answered = abi::encode(&validators::Reply::HaloCleared(vec![vec![7]]));
        assert_eq!(halo_cleared(Ok(answered)).unwrap(), vec![vec![7]]);
        let undecoded = abi::Refusal::new(
            abi::reason::INVALID_INPUT,
            "valset: Query did not decode: Unexpected variant tag: 7",
        );
        assert_eq!(halo_cleared(Err(undecoded)).unwrap(), Vec::<Vec<u8>>::new());
        let other = abi::Refusal::new(abi::reason::NOT_FOUND, "no such program");
        assert!(halo_cleared(Err(other)).is_err());
        let wrong = abi::encode(&validators::Reply::Members(Vec::new()));
        assert!(halo_cleared(Ok(wrong)).is_err());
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
