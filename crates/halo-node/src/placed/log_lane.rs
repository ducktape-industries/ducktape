//! What this computer shows its owner of the logs it keeps, over the halo role's own lane (`LOGS_LANE`) and beside the
//! chain. An ask counts for the account whose key signed it, so it may come through any node: what it is answered with
//! is sealed to a key made for that one ask. Anybody else's stream ends with nothing said.
use std::sync::Arc;

use abi::carrier::identity::{Answer, Read};
use abi::lane_follow::{Followed, LANE_FOLLOW, statement};
use abi::open::{self, Open};
use abi::role::halo::{LOGS_LANE, LogShow, LogShown};
use commonware_cryptography::Signer as _;
use futures::StreamExt as _;
use futures::stream::FuturesUnordered;
use halo::Streams;
use keyscheme::KeyScheme;
use node_client::carrier;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

use super::TARGET;
use super::log_asks::bound;
use super::run::Served;
use super::sealing::fresh_seeds;

/// The streams answered beside each other: past these the next waits.
const AT_ONCE: usize = 256;
/// More than any ask with the longest signature there is.
const ASK_BYTES: u64 = 64 * 1024;

pub(super) async fn shown(served: Arc<Served>) {
    let mut roles = served.roles.subscribe();
    loop {
        let Some(halo) = bound(&mut roles, None).await else {
            return;
        };
        let lane = format!("{halo}/{LOGS_LANE}");
        tokio::select! {
            () = shown_on(&served, &lane) => return,
            another = bound(&mut roles, Some(&halo)) => {
                if another.is_none() {
                    return;
                }
            }
        }
    }
}

async fn shown_on(served: &Served, lane: &str) {
    let streams: Streams<_> = match served.plane.streams_taking_relayed(lane, AT_ONCE) {
        Ok(streams) => streams,
        Err(taken) => {
            tracing::warn!(
                target: TARGET,
                event = "logs_lane_taken",
                %taken,
                "another binding on this halo holds the lane its owner reads the logs on"
            );
            return std::future::pending().await;
        }
    };
    let mut answering = FuturesUnordered::new();
    loop {
        tokio::select! {
            inbound = streams.accept(), if answering.len() < AT_ONCE => {
                let Some(inbound) = inbound else {
                    return;
                };
                answering.push(answered(served, lane, inbound.stream));
            }
            Some(()) = answering.next() => {}
        }
    }
}

async fn answered(served: &Served, lane: &str, mut stream: impl AsyncRead + AsyncWrite + Unpin) {
    let mut body = Vec::new();
    let read = (&mut stream).take(ASK_BYTES).read_to_end(&mut body).await;
    if read.is_err() {
        return;
    }
    match shows(served, lane, &body).await {
        Ok(Some(sealed)) => {
            let _ = stream.write_all(&sealed).await;
        }
        Ok(None) => {}
        Err(why) => tracing::warn!(
            target: TARGET,
            event = "log_unshown",
            %why,
            "the halo could not tell whether its owner asks to see a log; it shows none"
        ),
    }
    let _ = stream.shutdown().await;
}

/// The sealed answer to `body`, or none where it is no ask of this computer's owner.
async fn shows(served: &Served, lane: &str, body: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let me = served.key.public_key().as_ref().to_vec();
    let Some((show, key)) = signed(served.network.as_bytes(), lane, &me, body) else {
        return Ok(None);
    };
    let LogShow {
        to,
        program,
        before,
        lines,
    } = show;
    let shown: LogShown = if served.light.verifies() {
        Err("this computer believes nothing its node tells it unproven, whose key this is among it, so it shows its logs at the computer alone (`ducktape logs`)".to_owned())
    } else if is_the_owners(served, me, key).await? {
        let read = served.program_logs.read(program, before, lines).await;
        read.map(|read| Open::of(&read))
    } else {
        return Ok(None);
    };
    let sealed = delivery::seal(to, &fresh_seeds(), &abi::encode(&shown));
    Ok(sealed.ok())
}

/// The ask of a followed lane's body and the key that signed it for this lane of this computer.
fn signed(network: &[u8], lane: &str, me: &[u8], body: &[u8]) -> Option<(LogShow, Vec<u8>)> {
    let Followed {
        ask,
        key,
        signature,
    } = open::read(body)?;
    let words = statement(network, lane, me, &ask);
    let is_signed =
        |scheme: KeyScheme| scheme.verify(&key, LANE_FOLLOW.as_bytes(), &words, &signature);
    match KeyScheme::ALL.into_iter().any(is_signed) {
        true => Some((open::read(&ask)?, key)),
        false => None,
    }
}

async fn is_the_owners(served: &Served, me: Vec<u8>, key: Vec<u8>) -> Result<bool, String> {
    let of = async {
        let status = served.client.status().await?;
        let computer = carrier::computer(&served.client, &served.key, &status, me).await?;
        let read = Read::Account(key);
        let holder = carrier::identity(&served.client, &served.key, &status, read).await?;
        Ok::<_, node_client::Error>((computer.and_then(|computer| computer.owner), holder))
    };
    let (owner, holder) = of.await.map_err(|error| error.to_string())?;
    Ok(owner.is_some() && holder == Answer::Account(owner))
}

#[cfg(test)]
mod tests {
    use abi::encode;
    use commonware_cryptography::ed25519::PrivateKey;

    use super::*;

    const NETWORK: &[u8] = b"shop-1";
    const LANE: &str = "halo/logs";
    const ME: &[u8] = &[7; 32];

    fn show() -> LogShow {
        LogShow {
            to: [9; 32],
            program: "ducktape-industries/model".to_owned(),
            before: None,
            lines: 100,
        }
    }

    fn followed(lane: &str, node: &[u8]) -> Followed {
        let key = PrivateKey::from_seed(1);
        let ask = encode(&show());
        let words = statement(NETWORK, lane, node, &ask);
        Followed {
            ask,
            key: key.public_key().as_ref().to_vec(),
            signature: key.sign(LANE_FOLLOW.as_bytes(), &words).as_ref().to_vec(),
        }
    }

    #[test]
    fn an_ask_counts_for_the_key_that_signed_it_for_this_lane_of_this_computer() {
        let asked = followed(LANE, ME);
        let read = |followed: &Followed| signed(NETWORK, LANE, ME, &encode(followed));
        assert_eq!(read(&asked), Some((show(), asked.key.clone())));
        assert_eq!(read(&followed("halo/other", ME)), None);
        assert_eq!(read(&followed(LANE, &[8; 32])), None);
        let somebody_elses = Followed {
            key: PrivateKey::from_seed(2).public_key().as_ref().to_vec(),
            ..asked.clone()
        };
        assert_eq!(read(&somebody_elses), None);
        let another = Followed {
            ask: encode(&LogShow {
                to: [1; 32],
                ..show()
            }),
            ..asked
        };
        assert_eq!(read(&another), None, "a node between puts its own key in");
        assert_eq!(signed(NETWORK, LANE, ME, b"no ask"), None);
    }
}
