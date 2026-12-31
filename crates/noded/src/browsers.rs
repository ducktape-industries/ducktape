//! Browsers without the app that come by a link of a network. One that an introducer brings to this
//! computer is met where the key in its link opens something here now, and is served as whoever came by
//! the network's link alone. A page asks here (`/v1/meet`) to have one brought to a network that has no
//! web address, and a computer of one that has turns every browser away.
#[cfg(test)]
mod tests;

use std::fmt::Display;
use std::path::Path;
use std::sync::Arc;

use ::halo::browsers::Stream;
use ::halo::{Offering, Unasked, Unfound};
use abi::carrier::valset::{self, BROWSERS_BY_ADDRESS};
use abi::carrier::{Answer, Read};
use abi::chain::Layer;
use abi::{Refusal, reason, role};
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use connections::http::{Caller, Door};
use ducklink::ChainId;
use finding::{Founding, OFFERING, Offered, Sought, Turned};
use keyscheme::KeyScheme;
use node_client::Client;
use program_client::asks::identity as asks;
use rand_core::CryptoRng;
use seating::has_a_web_address;
use tokio::sync::mpsc;

use crate::wire::Introduced;
use crate::{Context, Daemon, Error, speaks};

const TARGET: &str = "ducktape::browsers";
const UNREAD: &str = "the offer does not read";

/// Goes on until the node ends. `node` is where this node answers inside this computer.
pub(crate) async fn meeting<E: Context>(mut context: E, daemon: Arc<Daemon<E>>, node: String) {
    let mut offers = daemon.halo.offers();
    let (opened, streams) = mpsc::unbounded_channel();
    let router = crate::server::halo_lane_router(daemon.clone());
    tokio::spawn(crate::halo::served_at(Streams(streams), router));
    let client = as_a_stranger(Client::new(node), &mut context);
    while let Some(offering) = offers.recv().await {
        let met = met(daemon.clone(), client.clone(), offering, opened.clone());
        tokio::spawn(met);
    }
}

/// Asks by a key drawn here, which stands for nobody: a network may answer only what is signed, and
/// whoever brings many offers waits so in the strangers' turns, never in this node's own.
fn as_a_stranger(client: Client, drawn: &mut impl CryptoRng) -> Client {
    let mut seed = [0; 32];
    drawn.fill_bytes(&mut seed);
    let key = PrivateKey::decode(Copying(&seed[..])).expect("any 32 bytes are an ed25519 key");
    client.asking_as(key)
}

/// Each stream a browser opens is one HTTP connection.
struct Streams(mpsc::UnboundedReceiver<Stream>);

impl Door for Streams {
    type Io = Stream;

    async fn accept(&mut self) -> (Stream, Caller) {
        let Some(stream) = self.0.recv().await else {
            return std::future::pending().await;
        };
        let caller = Caller::of(stream.held().clone(), None);
        (stream, caller)
    }
}

async fn met<E: Context>(
    daemon: Arc<Daemon<E>>,
    client: Client,
    offering: Offering,
    opened: mpsc::UnboundedSender<Stream>,
) {
    if let Err(turned) = admitted(&daemon, &client, &offering.offered).await {
        tracing::debug!(target: TARGET, event = "browser_refused", reason = %turned, "a browser an introducer brought is not met");
        return offering.refuse(turned).await;
    }
    let mut browser = match daemon.halo.meets(offering, &daemon.key).await {
        Ok(browser) => browser,
        Err(error) => {
            tracing::debug!(target: TARGET, event = "browser_unmet", %error, "a browser an introducer brought was not answered");
            return;
        }
    };
    while let Some(stream) = browser.accept().await {
        if opened.send(stream).is_err() {
            return;
        }
    }
}

/// Whether to tell a browser where this computer is.
async fn admitted<E: Context>(
    daemon: &Daemon<E>,
    client: &Client,
    offered: &Offered,
) -> Result<(), Turned> {
    is_for(daemon.founded.as_ref(), offered)?;
    let opens = opens(&daemon.dir, client, &offered.key).await;
    if !opens.map_err(unmet)? {
        return Err(Turned::Unopened);
    }
    let members = daemon.carried(Read::Valset(valset::Read::Members)).await;
    is_read_at_home(&members.map_err(unmet)?)?;
    let speaking = daemon.carried(Read::Valset(valset::Read::Speaking)).await;
    keeps_its_word(speaking, &daemon.identity)
}

fn unmet(why: impl Display) -> Turned {
    Turned::Unmet(why.to_string())
}

/// A page reads a network that has a web address there, and whoever put one before this computer may
/// have done it so that nobody learns where the computer is.
fn is_read_at_home(told: &Answer) -> Result<(), Turned> {
    match told {
        Answer::Valset(valset::Answer::Members(members)) => match has_a_web_address(members) {
            true => Err(Turned::Addressed),
            false => Ok(()),
        },
        _ => Err(unmet(
            "the validators program did not say who the members are",
        )),
    }
}

/// Whoever made or approved a link read in this computer's record that it tells no browser where it is. The
/// record is written again as an epoch opens, so after the last web address went it says so a while longer.
fn keeps_its_word(told: crate::Result<Answer>, me: &[u8]) -> Result<(), Turned> {
    match told {
        Ok(Answer::Valset(valset::Answer::Speaking(speaking))) => {
            match speaks::declares(&speaking, me, BROWSERS_BY_ADDRESS) {
                true => Err(Turned::Addressed),
                false => Ok(()),
            }
        }
        Err(Error::Refused(_)) => Ok(()),
        Ok(_) => Err(unmet(
            "the validators program did not say what the members declare",
        )),
        Err(error) => Err(unmet(error)),
    }
}

fn is_for(network: Option<&Founding>, offered: &Offered) -> Result<(), Turned> {
    let offer = offered.offer.read();
    let offer = offer.ok_or_else(|| Turned::Unmet(UNREAD.to_owned()))?;
    let this = network.and_then(Founding::id);
    let is_this_one = this.is_some_and(|this| this.authority() == offer.network);
    if !is_this_one {
        return Err(Turned::Unknown);
    }
    let scheme = KeyScheme::from_scheme(offered.scheme).ok_or(Turned::Unopened)?;
    let signed = offered.offer.bytes();
    match scheme.verify(&offered.key, OFFERING, signed, &offered.signature) {
        true => Ok(()),
        false => Err(Turned::Unopened),
    }
}

/// With an identity from before such keys, none opens anything.
async fn opens(dir: &Path, client: &Client, key: &[u8]) -> Result<bool, program_client::Error> {
    let status = client.status().await?;
    let identity = status.roles.bound(role::IDENTITY);
    let identity = identity.map_err(|refusal| refusal.sentence)?;
    let interface = program_client::interface(dir, client, identity).await?;
    let Ok(asked) = interface.encode_query(&asks::opens(abi::hex(key))) else {
        return Ok(false);
    };
    let answer = client.ask(Layer::Confirmed, identity, asked).await?;
    let told = program_client::reply(&interface, identity, &answer)?;
    Ok(told.pointer("/opens").is_some_and(|opens| !opens.is_null()))
}

impl<E: Context> Daemon<E> {
    pub(crate) async fn brings(&self, offered: &Offered) -> Result<Introduced, Refusal> {
        let offer = offered.offer.read();
        let offer = offer.ok_or_else(|| Refusal::new(reason::INVALID_INPUT, UNREAD))?;
        let named = offer.network.parse::<ChainId>();
        let named =
            named.map_err(|unread| Refusal::new(reason::INVALID_INPUT, unread.to_string()))?;
        let introducers = seating::coordinator_seats(&self.introducers.listed().borrow());
        let keys: Vec<PublicKey> = introducers.iter().map(|seat| seat.key.clone()).collect();
        let located = self.halo.look_up(&keys, &Sought::Id(named)).await;
        let located = located.map_err(|unfound| nowhere(&unfound))?;
        let answer = self.halo.brings(&located, offered).await;
        let answer = answer.map_err(|why| untaken(&why))?;
        let seat = introducers
            .iter()
            .find(|seat| seat.key == located.introducer);
        let at = seat.and_then(|seat| seat.halo.as_deref());
        Ok(Introduced {
            answer,
            introducer: resolved(at.unwrap_or_default()).await?,
        })
    }
}

/// Each address of an introducer, since a browser takes a name for one of its own network's.
async fn resolved(at: &str) -> Result<Vec<String>, Refusal> {
    let found = tokio::net::lookup_host(at).await;
    let found = found.map_err(|error| {
        let sentence = format!("the introducer {at} is not found: {error}");
        Refusal::new(reason::AWAY, sentence)
    })?;
    Ok(found.map(|at| at.to_string()).collect())
}

fn untaken(why: &Unasked) -> Refusal {
    let code = match why {
        Unasked::Turned(Turned::Unknown) => reason::NOT_FOUND,
        Unasked::Turned(Turned::Unopened) => reason::UNAUTHORIZED,
        Unasked::Turned(Turned::Addressed) => reason::WRONG_STATE,
        Unasked::Turned(Turned::Away) | Unasked::Unreached(_) | Unasked::Cut(_) => reason::AWAY,
        _ => reason::UNSUPPORTED,
    };
    Refusal::new(code, why.to_string())
}

/// What the introducers said of a network none of them led to: that it is away, or whatever else keeps
/// it, before that one of them does not know it.
fn nowhere(unfound: &[(PublicKey, Unfound)]) -> Refusal {
    let each = unfound.iter().map(|(_, why)| match why {
        Unfound::Unasked(why) => untaken(why),
        Unfound::Strange(why) => Refusal::new(reason::UNSUPPORTED, why.to_string()),
    });
    let known = each
        .clone()
        .find(|refusal| refusal.reason != reason::NOT_FOUND);
    known.or_else(|| each.clone().next()).unwrap_or_else(|| {
        let sentence = "this node knows no introducer to look a network up at";
        Refusal::new(reason::UNSUPPORTED, sentence)
    })
}
