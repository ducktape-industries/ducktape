//! Who halo seats: the members, validators and halo-cleared keys the chain names, and the lanes and
//! coordinators the halo program lists, read through a node's client; and whom identity knows of the
//! keys it seats nowhere (`introduced`). A client that seats nobody
//! links `node-client` alone, so nothing of halo's transport comes with it.
pub mod endpoint;
pub mod introduced;

use abi::carrier::{self, valset};
use abi::kernel::validators::Member;
use abi::role::halo::Coordinators;
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use halo::{Lane, Seat};
use node_client::wire::Status;
use node_client::{Client, Error, Result};

use endpoint::{Endpoint, Scheme};

pub struct Seating {
    pub seats: Vec<Seat>,
    pub lanes: Vec<Lane>,
    pub coordinators: Option<Vec<Seat>>,
}

/// The members as a node answered them. A closed network's node tells a key it does not know their keys
/// alone. A member that took its address back is told with it, beside its mark in `HaloCleared`.
pub struct Seated {
    pub seats: Vec<Seat>,
    pub keys_alone: bool,
}

impl Seated {
    pub fn of(members: &[Member], validators: &[Vec<u8>], cleared: &[Vec<u8>]) -> Seated {
        let addressed = |member: &Member| member.address.is_some() || !member.halo.is_empty();
        Seated {
            seats: seats(members, validators, cleared),
            keys_alone: !members.iter().any(addressed),
        }
    }
}

pub fn roles_the_seating_reads() -> [&'static str; 2] {
    let members = carrier::Read::Valset(valset::Read::Members);
    let lanes = carrier::Read::Halo(carrier::halo::Read::Lanes);
    [members.role(), lanes.role()]
}

/// The lanes a halo serves and the coordinators it asks, as the halo program lists them.
pub struct Laned {
    pub lanes: Vec<Lane>,
    pub coordinators: Option<Vec<Seat>>,
}

pub async fn seating(client: &Client, key: &PrivateKey, status: &Status) -> Result<Seating> {
    let Seated { seats, .. } = seated(client, key, status).await?;
    let Laned {
        lanes,
        coordinators,
    } = laned(client, key, status).await?;
    Ok(Seating {
        seats,
        lanes,
        coordinators,
    })
}

pub async fn seated(client: &Client, key: &PrivateKey, status: &Status) -> Result<Seated> {
    let read = |read: valset::Read| node_client::carrier::valset(client, key, status, read);
    let valset::Answer::Members(members) = read(valset::Read::Members).await? else {
        return Err(Error::corrupt(
            "the validators program answered Members with another answer",
        ));
    };
    let validators = node_client::carrier::validators(client, key, status).await?;
    let valset::Answer::HaloCleared(cleared) = read(valset::Read::HaloCleared).await? else {
        return Err(Error::corrupt(
            "the validators program answered HaloCleared with another answer",
        ));
    };
    Ok(Seated::of(&members, &validators, &cleared))
}

pub async fn laned(client: &Client, key: &PrivateKey, status: &Status) -> Result<Laned> {
    let read = |read| node_client::carrier::ask(client, key, status, carrier::Read::Halo(read));
    let lanes = read(carrier::halo::Read::Lanes).await?;
    let carrier::Answer::Halo(carrier::halo::Answer::Lanes(lanes)) =
        abi::decode(&lanes).map_err(Error::Decode)?
    else {
        return Err(Error::corrupt(
            "the halo program answered Lanes with another reply",
        ));
    };
    let coordinators = read(carrier::halo::Read::Coordinators)
        .await
        .ok()
        .and_then(|answer| abi::decode(&answer).ok())
        .and_then(|answer| match answer {
            carrier::Answer::Halo(carrier::halo::Answer::Coordinators(listed)) => {
                Some(coordinator_seats(&listed))
            }
            _ => None,
        });
    Ok(Laned {
        lanes,
        coordinators,
    })
}

pub fn coordinator_seats(listed: &Coordinators) -> Vec<Seat> {
    listed
        .list
        .iter()
        .filter_map(|coordinator| {
            Some(Seat {
                key: PublicKey::decode(Copying(coordinator.key.as_slice())).ok()?,
                halo: Some(coordinator.at.clone()),
                https: None,
                validator: false,
            })
        })
        .collect()
}

pub fn seats<'a>(
    members: impl IntoIterator<Item = &'a Member>,
    validators: &[Vec<u8>],
    cleared: &[Vec<u8>],
) -> Vec<Seat> {
    members
        .into_iter()
        .filter_map(|member| {
            let key = PublicKey::decode(Copying(member.key.as_slice())).ok()?;
            let validator = validators.contains(&member.key);
            let dialed_directly = !cleared.contains(&member.key) && !member.halo.is_empty();
            Some(Seat {
                key,
                halo: dialed_directly.then(|| member.halo.clone()),
                https: relay_address(member.address.as_deref()),
                validator,
            })
        })
        .collect()
}

/// The web address halo reaches a member at, where the one it registered is such an address.
pub fn relay_address(address: Option<&str>) -> Option<String> {
    let endpoint: Endpoint = address?.parse().ok()?;
    let web = matches!(endpoint.scheme, Scheme::Ws | Scheme::Wss);
    web.then(|| endpoint.to_string())
}

/// Whether a page in a browser reads the network at an address one of its `members` registered: a
/// `wss` one, since such a page asks nothing of an address without a certificate.
pub fn has_a_web_address(members: &[Member]) -> bool {
    let mut registered = members
        .iter()
        .filter_map(|member| member.address.as_deref()?.parse::<Endpoint>().ok());
    registered.any(|endpoint| endpoint.scheme == Scheme::Wss)
}

#[cfg(test)]
mod tests {
    use abi::kernel::validators::Member;
    use commonware_cryptography::Signer as _;
    use commonware_cryptography::ed25519::PrivateKey;

    use super::{Seated, coordinator_seats, relay_address, seats};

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
    fn a_member_that_took_its_address_back_is_not_one_whose_address_is_untold() {
        let registered = Member {
            key: PrivateKey::from_seed(1).public_key().as_ref().to_vec(),
            address: None,
            halo: "member.example:9100".to_owned(),
        };
        let untold = Member {
            halo: String::new(),
            ..registered.clone()
        };
        let cleared = [registered.key.clone()];
        for (member, keys_alone) in [(registered, false), (untold, true)] {
            let seated = Seated::of(&[member], &[], &cleared);
            assert_eq!(seated.keys_alone, keys_alone);
            assert_eq!(seated.seats[0].halo, None);
        }
    }

    #[test]
    fn a_coordinator_is_seated_at_its_address_and_one_with_no_node_key_is_left_out() {
        use abi::role::halo::{Coordinator, Coordinators};
        let key = PrivateKey::from_seed(1).public_key();
        let listed = Coordinators {
            sequence: 2,
            list: vec![
                Coordinator {
                    key: key.as_ref().to_vec(),
                    at: "coordinator.example:9100".into(),
                },
                Coordinator {
                    key: vec![1, 2, 3],
                    at: "broken.example:9100".into(),
                },
            ],
        };
        let seated = coordinator_seats(&listed);
        assert_eq!(seated.len(), 1);
        assert_eq!(seated[0].key, key);
        assert_eq!(seated[0].halo.as_deref(), Some("coordinator.example:9100"));
        assert_eq!(seated[0].https, None);
        assert!(!seated[0].validator);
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
