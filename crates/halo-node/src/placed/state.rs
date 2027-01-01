//! What a halo follows of the chain for itself: its roles, its own row and placements, and the voted
//! version. A node that is away is asked again at its next head. A follow the network refuses this
//! computer is asked again once its own row says it is claimed; any other refusal ends the follow.
use std::future::Future;
use std::sync::Arc;

use abi::protocol::LATEST;
use abi::role::halo::{
    COUNTS_BY_NAME, GIVEN, GIVEN_BY_NAME, GRANTS, LOG_KEPT, NODES, OPTIONAL, OWNER_GRANTS, SHARES,
    SLOTS,
};
use abi::{Refusal, Roles, reason, role};
use futures::StreamExt as _;
use host::ROLES;
use node_client::wire::{Head, Pushed, capabilities};
use tokio::sync::{mpsc, watch};
use tokio::task::AbortHandle;

use super::run::Served;
use super::{Registration, TARGET, approved};
use crate::mesh::vouched::{keyed, proven_roles};
use crate::mesh::way_in::WayIn;
use crate::tunnel::ToMember;

#[cfg(test)]
mod tests;

type Entries = Vec<(Vec<u8>, Vec<u8>)>;

struct Following {
    programs: Programs,
    task: AbortHandle,
}

#[derive(Clone, PartialEq, Eq)]
struct Programs {
    halo: String,
    validators: Option<String>,
}

impl Drop for Following {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// How the node failed what the halo asked of it.
enum Failed {
    /// The node did not answer, failed, is busy, or stands elsewhere on the chain: it is away.
    NodeAway,
    /// The node answered and refused: the halo cannot go on with it.
    Refused,
}

/// What moved of what the halo reads its placements from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Moved {
    /// Its own row, its slots, the grants they run with, whose log it keeps or what its owner approved, by this
    /// height.
    Placements(u64),
    /// The live code of these programs was written.
    Codes(Vec<String>),
    /// The follow of the live codes began anew: any of them may have been written unheard.
    EveryCode,
    /// The height the newest protocol version the network voted begins at.
    Version { begins: u64 },
    /// The network refused this computer a follow: only its own row, asked for, says how it stands.
    Untold,
}

/// How the follows tell the host what moved, and hear of it whether this computer is claimed.
#[derive(Clone)]
pub(crate) struct Claim {
    pub(super) registration: watch::Receiver<Registration>,
    pub(super) moved: mpsc::UnboundedSender<Moved>,
}

impl Claim {
    /// Has the host read this computer's own row again, until it finds it claimed.
    async fn found(&mut self) -> bool {
        self.registration.borrow_and_update();
        if self.moved.send(Moved::Untold).is_err() {
            return false;
        }
        while self.registration.changed().await.is_ok() {
            if *self.registration.borrow_and_update() == Registration::Held {
                return true;
            }
        }
        false
    }
}

pub(crate) async fn followed(served: Arc<Served>, me: Vec<u8>, mut claim: Claim) -> String {
    let mut heads = served.newest.subscribe();
    let client = &served.client;
    let named = match asked(|| client.capabilities(), &mut heads, "capabilities").await {
        Ok(named) => named,
        Err(why) => return format!("the node named no capabilities: {why}"),
    };
    if let Some(lacking) = lacking(&named) {
        return lacking.to_owned();
    }
    let (ended, mut unfollowed) = mpsc::unbounded_channel::<String>();
    let roles_prefixes = [ROLES.to_vec()];
    let mut placements: Option<Following> = None;
    let mut owed: Option<Roles> = None;
    loop {
        let follow = || client.follow(light::NETWORK, &roles_prefixes);
        let mut stream = match opened(follow, &mut heads, &mut claim, "roles").await {
            Ok(stream) => stream,
            Err(why) => return format!("the node refused to follow the roles: {why}"),
        };
        let mut seed = Vec::new();
        loop {
            tokio::select! {
                pushed = stream.next() => {
                    let Some(Ok(pushed)) = pushed else {
                        break;
                    };
                    match roles_told(pushed, &mut seed) {
                        Ok(Some(roles)) => owed = Some(roles),
                        Ok(None) => continue,
                        Err(why) => return why,
                    }
                }
                why = unfollowed.recv() => {
                    return why.unwrap_or_else(|| "the placements follow ended".to_owned());
                }
                changed = heads.changed(), if owed.is_some() => {
                    if changed.is_err() {
                        return "the halo stopped hearing heads".to_owned();
                    }
                }
            }
            let Some(told) = owed.take() else {
                continue;
            };
            let proven = match served.light.verifies() {
                true => Some(proven_roles(&served.light).await),
                false => None,
            };
            if !held(&told, proven.as_ref()) {
                owed = Some(told);
                continue;
            }
            let programs = told.get(role::HALO).map(|halo| Programs {
                halo: halo.clone(),
                validators: told.get(role::VALIDATORS).cloned(),
            });
            served.roles.send_replace(Some(told));
            placements = following(&served, &me, &claim, &ended, placements, programs);
        }
    }
}

fn lacking(named: &[String]) -> Option<&'static str> {
    let serves = |served: &str| named.iter().any(|name| name == served);
    if !serves(capabilities::FOLLOW) {
        return Some("the node serves no follow, so nothing tells the halo of its state");
    }
    if !serves(capabilities::SESSION) {
        return Some("the node serves no session, so no run reads and submits on one connection");
    }
    None
}

pub(crate) async fn asked<T, F, H>(
    ask: impl Fn() -> F,
    heads: &mut watch::Receiver<H>,
    asking: &str,
) -> node_client::Result<T>
where
    F: Future<Output = node_client::Result<T>>,
{
    until_served(ask, heads, asking, failed).await
}

pub(crate) async fn opened<T, F, H>(
    follow: impl Fn() -> F,
    heads: &mut watch::Receiver<H>,
    claim: &mut Claim,
    asking: &str,
) -> node_client::Result<T>
where
    F: Future<Output = node_client::Result<T>>,
{
    let mut refused: u64 = 0;
    loop {
        let error = match asked(&follow, heads, asking).await {
            Ok(followed) => return Ok(followed),
            Err(error) => error,
        };
        if !untold(&error) {
            return Err(error);
        }
        refused += 1;
        follow_untold(asking, refused, &error);
        if !claim.found().await {
            return Err(error);
        }
    }
}

/// Sends a frame a block up to `until` may still hold. A node that does not know its anchor before that
/// block stands behind it and holds no such frame, so it is sent the same one again at the next head.
pub(crate) async fn posted<T, F>(
    until: u64,
    post: impl Fn() -> F,
    heads: &mut watch::Receiver<Option<Head>>,
) -> node_client::Result<T>
where
    F: Future<Output = node_client::Result<T>>,
{
    let newest = heads.clone();
    let judged = |error: &node_client::Error| {
        let may_land = newest.borrow().is_none_or(|head| head.height < until);
        post_failed(error, may_land)
    };
    until_served(post, heads, "submit", judged).await
}

/// As `asked`, of a member the halo need not hear: one whose node refuses may serve it at a later head, once it knows
/// this computer. One that keeps no node has no head to serve it at, so it is asked again only once the halo's way in
/// moves: a node of before 17 December 2026 answers so too while it starts, and the way in moves to it once it tells
/// a head.
pub(super) async fn served_by<T, F, H>(
    member: &ToMember,
    ask: impl Fn() -> F,
    heads: &mut watch::Receiver<H>,
    way_in: &mut watch::Receiver<WayIn>,
    asking: &str,
) -> node_client::Result<T>
where
    F: Future<Output = node_client::Result<T>>,
{
    let judged = |_: &node_client::Error| match member.keeps_no_node() {
        true => Failed::Refused,
        false => Failed::NodeAway,
    };
    loop {
        way_in.borrow_and_update();
        let served = until_served(&ask, heads, asking, judged).await;
        let is_unserved = served.is_err() && member.keeps_no_node();
        if !is_unserved || way_in.changed().await.is_err() {
            return served;
        }
    }
}

async fn until_served<T, F, H>(
    ask: impl Fn() -> F,
    heads: &mut watch::Receiver<H>,
    asking: &str,
    judged: impl Fn(&node_client::Error) -> Failed,
) -> node_client::Result<T>
where
    F: Future<Output = node_client::Result<T>>,
{
    let mut away: u64 = 0;
    loop {
        let error = match ask().await {
            Ok(answer) => {
                node_back(asking, away);
                return Ok(answer);
            }
            Err(error) => error,
        };
        match judged(&error) {
            Failed::NodeAway => away += 1,
            Failed::Refused => return Err(error),
        }
        node_away(asking, away, &error);
        heads.borrow_and_update();
        if heads.changed().await.is_err() {
            return Err(error);
        }
    }
}

fn node_away(asking: &str, away: u64, error: &node_client::Error) {
    if away.is_power_of_two() {
        tracing::info!(
            target: TARGET,
            event = "halo_node_away",
            asking,
            attempts = away,
            %error,
            "the node did not serve what the halo asked; the halo keeps what it runs and asks again at the node's next head"
        );
    }
}

fn follow_untold(asking: &str, refused: u64, error: &node_client::Error) {
    if refused.is_power_of_two() {
        tracing::info!(
            target: TARGET,
            event = "halo_untold",
            asking,
            refused,
            %error,
            "the network refused this computer what the halo asked; the halo asks how it stands and asks this again once it is claimed"
        );
    }
}

fn node_back(asking: &str, away: u64) {
    let was_away = away > 0;
    if was_away {
        tracing::info!(
            target: TARGET,
            event = "halo_node_back",
            asking,
            attempts = away,
            "the node serves what the halo asked again"
        );
    }
}

fn failed(error: &node_client::Error) -> Failed {
    use node_client::Error;
    match error {
        Error::Io(_) | Error::Closed | Error::Unfollowed(_) | Error::Short | Error::Cut => {
            Failed::NodeAway
        }
        Error::Failed { status, .. } => failed_with(*status),
        Error::Http(error) => http_failed(error),
        Error::Ws(error) => ws_failed(error),
        Error::Refused(refusal) => read_refused(refusal),
        Error::Decode(_)
        | Error::Unlanded
        | Error::Unheld { .. }
        | Error::Setup(_)
        | Error::Missing(_)
        | Error::Misnamed(_) => Failed::Refused,
    }
}

fn read_refused(refusal: &Refusal) -> Failed {
    match refusal.reason.as_str() {
        reason::ANCHOR => Failed::NodeAway,
        _ => Failed::Refused,
    }
}

/// The network refused this read to this computer, as one that answers its own alone does until the
/// computer is claimed.
pub(crate) fn untold(error: &node_client::Error) -> bool {
    matches!(error, node_client::Error::Refused(refusal) if refusal.reason == reason::UNAUTHORIZED)
}

fn post_failed(error: &node_client::Error, may_land: bool) -> Failed {
    match error {
        node_client::Error::Refused(_) if !may_land => Failed::Refused,
        error => failed(error),
    }
}

pub(crate) fn away(error: &node_client::Error) -> bool {
    matches!(failed(error), Failed::NodeAway)
}

fn failed_with(status: u16) -> Failed {
    let the_node_failed = status >= 500;
    let the_node_is_busy = status == 429;
    let away = the_node_failed || the_node_is_busy;
    match away {
        true => Failed::NodeAway,
        false => Failed::Refused,
    }
}

fn http_failed(error: &reqwest::Error) -> Failed {
    if let Some(status) = error.status() {
        return failed_with(status.as_u16());
    }
    let unanswered =
        error.is_connect() || error.is_request() || error.is_body() || error.is_timeout();
    match unanswered {
        true => Failed::NodeAway,
        false => Failed::Refused,
    }
}

fn ws_failed(error: &tokio_tungstenite::tungstenite::Error) -> Failed {
    use tokio_tungstenite::tungstenite::Error as Ws;
    match error {
        Ws::Http(response) => failed_with(response.status().as_u16()),
        Ws::Io(_) | Ws::ConnectionClosed | Ws::AlreadyClosed | Ws::Protocol(_) => Failed::NodeAway,
        _ => Failed::Refused,
    }
}

fn held(told: &Roles, proven: Option<&Result<Roles, String>>) -> bool {
    match proven {
        None => true,
        Some(Ok(proven)) => proven == told,
        Some(Err(why)) => {
            tracing::info!(
                target: TARGET,
                event = "roles_unproven",
                %why,
                "the roles the node told are not proven yet; the halo holds the ones it had and proves again on the next head"
            );
            false
        }
    }
}

fn roles_told(pushed: Pushed, seed: &mut Entries) -> Result<Option<Roles>, String> {
    let value = match pushed {
        Pushed::Seed { entries, .. } => {
            seed.extend(entries);
            None
        }
        Pushed::Seeded { .. } => (std::mem::take(seed).into_iter())
            .find(|(key, _)| key == ROLES)
            .map(|(_, value)| value),
        Pushed::Block { writes, .. } => (writes.into_iter())
            .find(|(key, _)| key == ROLES)
            .and_then(|(_, value)| value),
        Pushed::Answer { .. } | Pushed::Flushed { .. } => None,
    };
    let Some(value) = value else {
        return Ok(None);
    };
    let roles = abi::decode(&value)
        .map_err(|refusal| format!("the network's roles do not read: {}", refusal.sentence))?;
    Ok(Some(roles))
}

fn following(
    served: &Arc<Served>,
    me: &[u8],
    claim: &Claim,
    ended: &mpsc::UnboundedSender<String>,
    held: Option<Following>,
    programs: Option<Programs>,
) -> Option<Following> {
    let same = held.as_ref().map(|following| &following.programs) == programs.as_ref();
    if same {
        return held;
    }
    drop(held);
    let programs = programs?;
    let placed = placed(
        served.clone(),
        programs.halo.clone(),
        halo_prefixes(me),
        placements_moved,
        claim.clone(),
    );
    let coded = self::placed(
        served.clone(),
        host::PROGRAMS.to_owned(),
        vec![Vec::new()],
        codes_moved,
        claim.clone(),
    );
    let voted = voted(served.clone(), programs.validators.clone(), claim.clone());
    let ended = ended.clone();
    let task = tokio::spawn(async move {
        let why = tokio::select! {
            why = placed => why,
            why = coded => why,
            why = voted => why,
        };
        let _ = ended.send(why);
    });
    Some(Following {
        programs,
        task: task.abort_handle(),
    })
}

fn halo_prefixes(me: &[u8]) -> Vec<Vec<u8>> {
    let [approved, places] = approved::rows_of(me);
    vec![
        keyed(NODES.as_bytes(), me),
        keyed(OWNER_GRANTS.as_bytes(), me),
        keyed(GIVEN.as_bytes(), me),
        keyed(SHARES.as_bytes(), me),
        keyed(SLOTS.as_bytes(), me),
        keyed(LOG_KEPT.as_bytes(), me),
        approved,
        places,
        GRANTS.as_bytes().to_vec(),
        OPTIONAL.as_bytes().to_vec(),
        COUNTS_BY_NAME.as_bytes().to_vec(),
        GIVEN_BY_NAME.as_bytes().to_vec(),
    ]
}

/// Only what the halo tells of itself waits on this, so a node that refuses it does not end the halo.
async fn voted(served: Arc<Served>, validators: Option<String>, claim: Claim) -> String {
    if let Some(validators) = validators {
        let latest = vec![LATEST.as_bytes().to_vec()];
        let why = placed(served, validators, latest, version_moved, claim).await;
        tracing::info!(
            target: TARGET,
            event = "versions_unfollowed",
            %why,
            "the halo no longer hears which version its network votes; it goes on as it was"
        );
    }
    std::future::pending().await
}

async fn placed(
    served: Arc<Served>,
    program: String,
    prefixes: Vec<Vec<u8>>,
    read: fn(&Pushed) -> Option<Moved>,
    mut claim: Claim,
) -> String {
    let mut heads = served.newest.subscribe();
    let client = &served.client;
    loop {
        let follow = || client.follow(&program, &prefixes);
        let mut stream = match opened(follow, &mut heads, &mut claim, "placements").await {
            Ok(stream) => stream,
            Err(why) => return format!("the node refused to follow {program}: {why}"),
        };
        while let Some(Ok(pushed)) = stream.next().await {
            let Some(told) = read(&pushed) else {
                continue;
            };
            if claim.moved.send(told).is_err() {
                return "the halo stopped hearing its placements".to_owned();
            }
        }
    }
}

pub(crate) fn moved_at(pushed: &Pushed) -> Option<u64> {
    match pushed {
        Pushed::Seeded { height } => Some(*height),
        Pushed::Block { height, writes, .. } => (!writes.is_empty()).then_some(*height),
        Pushed::Seed { .. } | Pushed::Answer { .. } | Pushed::Flushed { .. } => None,
    }
}

fn placements_moved(pushed: &Pushed) -> Option<Moved> {
    moved_at(pushed).map(Moved::Placements)
}

fn version_moved(pushed: &Pushed) -> Option<Moved> {
    let latest = LATEST.as_bytes();
    let written = match pushed {
        Pushed::Seed { entries, .. } => (entries.iter())
            .find(|(key, _)| key == latest)
            .map(|(_, value)| value),
        Pushed::Block { writes, .. } => (writes.iter())
            .find(|(key, _)| key == latest)
            .and_then(|(_, value)| value.as_ref()),
        Pushed::Seeded { .. } | Pushed::Answer { .. } | Pushed::Flushed { .. } => None,
    };
    let begins = abi::decode(written?).ok()?;
    Some(Moved::Version { begins })
}

fn codes_moved(pushed: &Pushed) -> Option<Moved> {
    match pushed {
        Pushed::Seeded { .. } => Some(Moved::EveryCode),
        Pushed::Block { writes, .. } => {
            let programs: Vec<String> = (writes.iter())
                .map(|(program, _)| String::from_utf8_lossy(program).into_owned())
                .collect();
            (!programs.is_empty()).then_some(Moved::Codes(programs))
        }
        Pushed::Seed { .. } | Pushed::Answer { .. } | Pushed::Flushed { .. } => None,
    }
}
