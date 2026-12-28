//! What a node tells of itself and its network to whoever may read there, each fact by a name, at a
//! route of its own. A client carries an ask and its answer for code it doesn't trust, reading neither,
//! so nothing is told here that asks the node to act, that its owner alone may know, or that is in a
//! program's state, which that program answers for. What a node learns to tell later is a line here with
//! an ask and an answer of its own; both only ever gain fields at the end.
use std::cmp::Reverse;

use abi::open::Open;
use borsh::{BorshDeserialize, BorshSerialize};
use serde::{Deserialize, Serialize};

use crate::health::Slow;

pub const UNDER: &str = "/v1/tells/";

pub trait Tell {
    const NAME: &'static str;
    const ROUTE: &'static str;
    type Ask: BorshSerialize + BorshDeserialize;
    type Answer: BorshSerialize + BorshDeserialize;
}

macro_rules! tells {
    ($($tell:ident, $name:literal, $ask:ty => $answer:ty;)+) => {
        $(
            pub enum $tell {}

            impl Tell for $tell {
                const NAME: &'static str = $name;
                const ROUTE: &'static str = concat!("/v1/tells/", $name);
                type Ask = $ask;
                type Answer = $answer;
            }
        )+

        pub const NAMES: &[&str] = &[$($name),+];
    };
}

tells! {
    Network, "network", () => crate::Network;
    SlowBlocks, "slow_blocks", SlowBlocksAsk => SlowBlocksPage;
    Storage, "storage", crate::storage::Ask => crate::storage::Page;
    Traffic, "traffic", crate::traffic::Ask => crate::traffic::Page;
    Catalog, "catalog", crate::CatalogAsk => crate::CatalogPage;
    Pack, "pack", crate::CatalogAsk => crate::PackPage;
    Core, "core", () => crate::CoreOffer;
    CoreSource, "core_source", () => crate::CoreSource;
}

/// The route a name is told at, known to this build or not, for a client that carries the ask of
/// somebody it doesn't trust: none where the name could lead anywhere else.
pub fn route(name: &str) -> Option<String> {
    let of_a_name = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_';
    let is_a_name = !name.is_empty() && name.bytes().all(of_a_name);
    is_a_name.then(|| format!("{UNDER}{name}"))
}

/// The blocks from `since` up to `before`, newest first, that the node remembers it was slow to apply.
#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct SlowBlocksAsk {
    pub since: u64,
    pub before: Option<u64>,
    pub limit: u32,
}

/// It remembers the newest of them since it started, from `oldest_remembered` on.
#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct SlowBlocksPage {
    pub observed_at_ms: u64,
    pub node_started_at_ms: u64,
    pub node_started_at_height: u64,
    pub tip_height: u64,
    pub block_time_ms: u64,
    pub oldest_remembered: Option<u64>,
    pub next_before: Option<u64>,
    pub blocks: Vec<Open<SlowBlock>>,
}

#[derive(
    Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, BorshSerialize, BorshDeserialize,
)]
pub struct SlowBlock {
    pub height: u64,
    pub total_ms: u64,
    pub behind_ms: u64,
    pub commands: u64,
    pub commands_ms: u64,
    pub executing_ms: u64,
    pub committing_ms: u64,
    pub verifying_ms: u64,
    pub publishing_ms: u64,
    pub recording_ms: u64,
    pub proposer_ms: u64,
    pub history_ms: u64,
    pub receipting_ms: u64,
    pub seating_ms: u64,
    pub snapshot_ms: u64,
    pub slowest: Option<SlowestFrame>,
    pub commit_step: Option<CommitStep>,
}

#[derive(
    Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, BorshSerialize, BorshDeserialize,
)]
pub struct SlowestFrame {
    pub ms: u64,
    pub program: String,
    pub position: u32,
    pub tx: String,
}

#[derive(
    Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, BorshSerialize, BorshDeserialize,
)]
pub struct CommitStep {
    pub step: String,
    pub program: Option<String>,
    pub ms: u64,
}

impl SlowBlocksPage {
    /// This page with the blocks `asked` names out of `slow`, whatever order those are in.
    pub fn of<'a>(
        self,
        asked: &SlowBlocksAsk,
        slow: impl IntoIterator<Item = &'a Slow>,
    ) -> SlowBlocksPage {
        let is_asked = |slow: &&Slow| {
            let is_before = asked.before.is_none_or(|before| slow.height < before);
            slow.height >= asked.since && is_before
        };
        let mut blocks: Vec<&Slow> = slow.into_iter().filter(is_asked).collect();
        blocks.sort_by_key(|slow| Reverse(slow.height));
        blocks.dedup_by_key(|slow| slow.height);
        let limit = asked.limit as usize;
        let has_more = blocks.len() > limit;
        blocks.truncate(limit);
        let last = blocks.last().map(|slow| slow.height);
        SlowBlocksPage {
            next_before: last.filter(|_| has_more),
            blocks: blocks
                .into_iter()
                .map(|slow| Open::of(&SlowBlock::from(slow)))
                .collect(),
            ..self
        }
    }
}

impl From<&Slow> for SlowBlock {
    fn from(slow: &Slow) -> SlowBlock {
        let shown = |program: &String| abi::shown_name(program).to_owned();
        SlowBlock {
            height: slow.height,
            total_ms: slow.total_ms,
            behind_ms: slow.behind_ms,
            commands: slow.commands,
            commands_ms: slow.commands_ms,
            executing_ms: slow.executing_ms,
            committing_ms: slow.committing_ms,
            verifying_ms: slow.verifying_ms,
            publishing_ms: slow.publishing_ms,
            recording_ms: slow.recording_ms,
            proposer_ms: slow.proposer_ms,
            history_ms: slow.history_ms,
            receipting_ms: slow.receipting_ms,
            seating_ms: slow.seating_ms,
            snapshot_ms: slow.snapshot_ms,
            slowest: slow.slowest.as_ref().map(|frame| SlowestFrame {
                ms: frame.ms,
                program: shown(&frame.program),
                position: frame.position,
                tx: frame.tx.clone(),
            }),
            commit_step: slow.commit_step.as_ref().map(|step| CommitStep {
                step: step.step.clone(),
                program: step.program.as_ref().map(shown),
                ms: step.ms,
            }),
        }
    }
}

#[cfg(test)]
mod tests;
