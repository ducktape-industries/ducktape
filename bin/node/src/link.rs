//! What leads somebody to this network: its link, and the text a new computer joins by, which is that
//! link once the network's programs take a computer by it.
use std::sync::Arc;

use abi::carrier::{self, Answer, Read, valset};
use abi::reason;
use ducklink::{Computer, Lets, NetworkLink};
use finding::Card;
use host::Layer;
use node_client::Error;
use node_seal::invite::Invite;
use node_seal::reach::Signed;
use noded::wire::Status;
use noded::{Client, Pass, Workspace};

use crate::Sentence as _;

/// The key this computer reads the network by.
type Reader = Arc<dyn keyscheme::Signer>;

/// How far the network's link leads somebody here.
pub enum Leads {
    /// From anywhere: a coordinator the network lists finds it.
    Anywhere,
    /// Between the devices on one network with these, since the network lists no coordinator.
    Beside(Vec<Computer>),
    Nowhere,
}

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
pub fn written(card: &Card, invite: Option<Invite>, leads: &Leads) -> Result<NetworkLink, String> {
    link(card, invite, leads).ok_or_else(|| {
        format!(
            "no link names {}: a link holds a network's name in letters, digits and hyphens alone",
            card.founding.network
        )
    })
}

fn link(card: &Card, invite: Option<Invite>, leads: &Leads) -> Option<NetworkLink> {
    let computers = match leads {
        Leads::Beside(computers) => computers.clone(),
        Leads::Anywhere | Leads::Nowhere => Vec::new(),
    };
    match invite {
        Some(invite) => card.link(Lets::Invited(invite.0), computers),
        None => Some(NetworkLink {
            network: card.founding.id()?,
            brings: None,
        }),
    }
}

/// How far the network's link leads, with an invite in it or not: only one that `invites` says where a
/// computer is.
pub async fn leads(
    client: &Client,
    reader: &Reader,
    status: &Status,
    card: &Card,
    invites: bool,
) -> Result<Leads, String> {
    let lists_none = card.coordinators.list.is_empty();
    if lists_none {
        return match invites {
            true => beside(client, reader).await,
            false => Ok(Leads::Beside(Vec::new())),
        };
    }
    let is_found = is_found(client, &**reader, status, card).await?;
    Ok(match is_found {
        true => Leads::Anywhere,
        false => Leads::Nowhere,
    })
}

/// To the computer that was asked, by its addresses on its own networks alone: a link is passed on, and
/// where a home is on the internet is for its network's own.
async fn beside(client: &Client, reader: &Reader) -> Result<Leads, String> {
    let told = client.clone().asking_as(reader.clone()).whereabouts().await;
    let at_home = told.sentence()?.filter(|told| !told.inside.is_empty());
    Ok(at_home.map_or(Leads::Nowhere, |told| {
        Leads::Beside(vec![Computer {
            key: told.computer,
            at: told.inside,
        }])
    }))
}

/// Whether a coordinator finds the network by its link: a computer that runs it says so for as long as
/// one takes its card.
async fn is_found(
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

/// What whoever passes the link on is to know of where it leads, where that is not here from anywhere.
pub fn said_of(leads: &Leads, card: &Card, invites: bool) -> Option<String> {
    match (leads, invites) {
        (Leads::Anywhere, _) => None,
        (Leads::Beside(_), true) => Some(
            "This network lists no coordinator, so this link leads here only from a device on a \
             network this computer is on too: the same Wi-Fi, or the same private network. It works \
             until this computer has other addresses there."
                .to_owned(),
        ),
        (Leads::Beside(_), false) => Some(
            "This network lists no coordinator, so this link opens it only on a device that has \
             opened it before. `ducktape link --invite` prints one that leads a new device here, on \
             the same Wi-Fi or private network."
                .to_owned(),
        ),
        (Leads::Nowhere, _) => Some(leads_nowhere(card)),
    }
}

/// Why the network's link leads nobody here, and what makes it lead here.
fn leads_nowhere(card: &Card) -> String {
    let is_listed_nowhere = card.coordinators.list.is_empty();
    let why = match (is_listed_nowhere, card.founding.first_seated()) {
        (true, _) => {
            "it lists none, and this computer is on no Wi-Fi or private network where another device \
             reaches it. The validators' vote names one"
        }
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
/// network's programs do not take a computer by its link yet, or that link leads nowhere yet, or that
/// node has no card of it. Refused where that text leads nowhere either.
pub async fn for_a_computer(
    workspace: &Workspace,
    client: &Client,
    reader: &Reader,
    status: &Status,
    access: Signed,
    invite: Invite,
) -> Result<String, String> {
    let joins = halo_node::joins_by_link(client, workspace.dir(), status);
    let card = match joins.await.sentence()? {
        true => carded(client).await?,
        false => None,
    };
    if let Some(card) = card {
        let leads = leads(client, reader, status, &card, true).await?;
        let linked = link(&card, Some(invite), &leads);
        let leads_here = !matches!(leads, Leads::Nowhere);
        if let Some(linked) = linked.filter(|_| leads_here) {
            return Ok(linked.to_string());
        }
    }
    if access.access.coordinators.is_empty() {
        return Err(
            "this network names no coordinator, so no line leads a computer here: the validators' \
             vote names one"
                .to_owned(),
        );
    }
    let of_the_node = Pass {
        signed: access,
        invite: Some(invite.0),
    };
    Ok(of_the_node.linked())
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
            (unlisted, "it lists none, and this computer is on no Wi-Fi"),
            (unnamed, "its first block names no computers"),
            (listed, "none that it lists has taken its card"),
        ] {
            let said = said_of(&Leads::Nowhere, &card, true).unwrap();
            assert!(said.contains(why), "{said}");
        }
    }

    #[test]
    fn an_invite_to_a_network_nobody_finds_leads_to_its_computer_and_a_bare_link_says_what_does() {
        let card = card(&founded_by(FIRST), 1, FIRST, 1);
        let at_home = Computer {
            key: vec![1; 32],
            at: vec!["192.168.0.7:9100".to_owned()],
        };
        let leads = Leads::Beside(vec![at_home.clone()]);
        let invited = written(&card, Some(Invite::mint()), &leads).unwrap();
        assert_eq!(invited.brings.unwrap().computers, [at_home]);
        let said = said_of(&leads, &card, true).unwrap();
        assert!(said.contains("the same Wi-Fi"), "{said}");
        let bare = written(&card, None, &leads).unwrap();
        assert_eq!(bare.brings, None);
        let said = said_of(&leads, &card, false).unwrap();
        assert!(said.contains("link --invite"), "{said}");
        assert_eq!(said_of(&Leads::Anywhere, &card, true), None);
    }

    #[test]
    fn the_invite_a_link_or_an_older_text_holds_is_read_from_either() {
        let card = card(&founded_by(FIRST), 1, FIRST, 1);
        let invite = Invite::mint();
        let linked = link(&card, Some(invite), &Leads::Anywhere).unwrap();
        let linked = linked.to_string();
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
        let bare = link(&card, None, &Leads::Anywhere).unwrap().to_string();
        assert!(!bare.contains('#'), "{bare}");
        for text in [bare, pass.linked()] {
            let Err(why) = invite_in(&text) else {
                panic!("{text} invites nobody");
            };
            assert!(why.contains("holds no invite"), "{why}");
        }
    }
}
