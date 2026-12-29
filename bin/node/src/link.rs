//! What leads somebody to this network: its link, and the text a new computer joins by, which is that
//! link once the network's programs take a computer by it.
use abi::carrier::{self, Answer, Read, valset};
use abi::reason;
use ducklink::{Lets, NetworkLink};
use finding::Card;
use host::Layer;
use node_client::Error;
use node_seal::invite::Invite;
use node_seal::reach::Signed;
use noded::wire::Status;
use noded::{Client, Pass, Workspace};

use crate::Sentence as _;

/// The invite in a text of either form.
pub fn invite_in(text: &str) -> Result<Invite, String> {
    let invite = match NetworkLink::meant(text) {
        Some(link) => match link.sentence()?.brings.map(|brings| brings.lets) {
            Some(Lets::Invited(secret)) => Some(secret),
            Some(Lets::OwnDevice) | None => None,
        },
        None => Pass::read(text).sentence()?.invite,
    };
    invite.map(Invite).ok_or_else(|| {
        "this text holds no invite: `ducktape link --invite` prints one that does".to_owned()
    })
}

/// The card of the network, as the computer of it that was asked signed it.
pub async fn card(client: &Client) -> Result<Card, String> {
    client.card().await.sentence()?.read().sentence()
}

/// The network's link, with `invite` in it for somebody who is not on the network.
pub fn written(card: &Card, invite: Option<Invite>) -> Result<NetworkLink, String> {
    link(card, invite).ok_or_else(|| {
        format!(
            "no link names {}: a link holds a network's name in letters, digits and hyphens alone",
            card.founding.network
        )
    })
}

fn link(card: &Card, invite: Option<Invite>) -> Option<NetworkLink> {
    match invite {
        Some(invite) => card.link(Lets::Invited(invite.0)),
        None => Some(NetworkLink {
            network: card.founding.id()?,
            brings: None,
        }),
    }
}

/// Whether the network's link leads anybody here: a computer that runs it says so for as long as an
/// introducer takes its card.
pub async fn leads_here(
    client: &Client,
    reader: &dyn keyscheme::Signer,
    status: &Status,
    card: &Card,
) -> Result<bool, String> {
    let asked = abi::encode(&Read::Valset(valset::Read::Speaking));
    let program = carrier::PROGRAM;
    let answer = crate::json::ask(client, reader, status, program, asked, Layer::Confirmed);
    let answer = answer.await?;
    let Answer::Valset(valset::Answer::Speaking(speaking)) =
        abi::decode(&answer).map_err(|refusal| refusal.sentence)?
    else {
        return Err("the validators program answered Speaking with something else".to_owned());
    };
    let runs = speaking
        .iter()
        .filter(|(key, _)| card.seated.validators.contains(key));
    let mut speaks = runs.flat_map(|(_, speaks)| speaks);
    Ok(speaks.any(|name| name == valset::FOUND_BY_LINK))
}

/// Why the network's link leads nobody here, and what makes it lead here.
pub fn leads_nowhere(card: &Card) -> String {
    let is_listed_nowhere = card.coordinators.list.is_empty();
    let why = match (is_listed_nowhere, card.founding.first_seated()) {
        (true, _) => "it lists none. The validators' vote names one",
        (false, None) => {
            "its first block names no computers, so it cannot register itself. The coordinator's \
             operator enters it once, by the card `ducktape card` prints"
        }
        (false, Some(_)) => {
            "none that it lists has taken its card. Each computer that runs the network hands the \
             card in as it links to one"
        }
    };
    format!(
        "No coordinator finds this network by its link, so the link leads nobody here: {why}. \
         Until then `ducktape access` prints the text an app reaches this node with."
    )
}

/// What a new computer joins by with `invite`: `access`, the word of the node asked, where the
/// network's programs do not take a computer by its link yet, or that link finds nothing yet, or that
/// node has no card of it.
pub async fn for_a_computer(
    workspace: &Workspace,
    client: &Client,
    reader: &dyn keyscheme::Signer,
    status: &Status,
    access: Signed,
    invite: Invite,
) -> Result<String, String> {
    let joins = halo_node::joins_by_link(client, workspace.dir(), status);
    let card = match joins.await.sentence()? {
        true => carded(client).await?,
        false => None,
    };
    let linked = match card {
        Some(card) => {
            let leads_here = leads_here(client, reader, status, &card).await?;
            leads_here.then(|| link(&card, Some(invite))).flatten()
        }
        None => None,
    };
    let of_the_node = || Pass {
        signed: access,
        invite: Some(invite.0),
    };
    Ok(linked.map_or_else(|| of_the_node().linked(), |link| link.to_string()))
}

async fn carded(client: &Client) -> Result<Option<Card>, String> {
    match client.card().await {
        Ok(card) => card.read().map(Some).sentence(),
        Err(Error::Refused(refusal)) if refusal.reason == reason::NOT_FOUND => Ok(None),
        Err(Error::Failed { status: 404, .. }) => Ok(None),
        Err(error) => Err(error).sentence(),
    }
}

#[cfg(test)]
mod tests {
    use abi::role::halo::{Coordinator, Coordinators};
    use commonware_cryptography::Signer as _;
    use commonware_cryptography::ed25519::PrivateKey;
    use finding::Founding;
    use finding::testkit::{FIRST, card, founded_by};
    use node_seal::reach::Access;

    use super::*;

    #[test]
    fn why_a_link_leads_nowhere_is_said_by_the_network_itself() {
        let unlisted = card(&founded_by(FIRST), 1, FIRST, 1);
        let listed = Card {
            coordinators: Coordinators {
                sequence: 1,
                list: vec![Coordinator {
                    key: vec![9; 32],
                    at: "203.0.113.9:9100".to_owned(),
                }],
            },
            ..unlisted.clone()
        };
        let unnamed = Card {
            founding: Founding {
                beginning: None,
                ..founded_by(FIRST)
            },
            ..listed.clone()
        };
        for (card, why) in [
            (unlisted, "it lists none"),
            (unnamed, "its first block names no computers"),
            (listed, "none that it lists has taken its card"),
        ] {
            let said = leads_nowhere(&card);
            assert!(said.contains(why), "{said}");
        }
    }

    #[test]
    fn the_invite_a_link_or_an_older_text_holds_is_read_from_either() {
        let card = card(&founded_by(FIRST), 1, FIRST, 1);
        let invite = Invite::mint();
        let linked = link(&card, Some(invite)).unwrap().to_string();
        let node = PrivateKey::from_seed(2);
        let access = Access {
            node: node.public_key().as_ref().try_into().unwrap(),
            chain: "pond".to_owned(),
            coordinators: Vec::new(),
            sequence: 1,
        };
        let mut pass = Pass {
            signed: access.sign(&node),
            invite: Some(invite.0),
        };
        for text in [linked, pass.linked()] {
            assert_eq!(invite_in(&text).unwrap().0, invite.0, "{text}");
        }
        pass.invite = None;
        let bare = link(&card, None).unwrap().to_string();
        assert!(!bare.contains('#'), "{bare}");
        for text in [bare, pass.linked()] {
            let Err(why) = invite_in(&text) else {
                panic!("{text} invites nobody");
            };
            assert!(why.contains("holds no invite"), "{why}");
        }
    }
}
