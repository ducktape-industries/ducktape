// `/v1/health`: whether the chain is slow and why, in one JSON answer: the tip and the block rate up to
// now, the slow blocks, what every block and query since the node started spent, by kind of work where
// asked, the build, members, roles, the blob store, the requests under way and the activity index.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arc_swap::ArcSwapOption;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use host::Ran;

use crate::activity::Standing;
use crate::run::ms;
use crate::wire::activity::Indexed;
use crate::wire::health::{
    Activity, BlobStore, Build, ByProgram, Framed, HaloLinked, Held, Member, Rate, Refused,
    Remembered, Spent, Tipped,
};
pub(crate) use crate::wire::health::{Health, Inside, Scheduled, Slow, Slowest, Step};
use crate::wire::tells::{SlowBlocksAsk, SlowBlocksPage};
use crate::wire::{Head, NODE_CONTRACT};
use crate::work::{Frames, List, Wanted};
use crate::{Context, Daemon, Error, Result};
use node_home::RING;

const RATE_FLOOR_SHARE: f64 = 0.7;
const MOST_KINDS: usize = 20;

struct Kept {
    slow: Slow,
    programs: BTreeMap<String, Ran>,
    frames: Frames,
}

pub(crate) struct Slowed {
    slots: Box<[ArcSwapOption<Kept>]>,
    next: AtomicU64,
}

impl Slowed {
    pub(crate) fn new() -> Slowed {
        Slowed {
            slots: (0..RING).map(|_| ArcSwapOption::empty()).collect(),
            next: AtomicU64::new(0),
        }
    }

    pub(crate) fn keep(&self, slow: Slow, programs: BTreeMap<String, Ran>, frames: Frames) {
        let at = self.next.fetch_add(1, Ordering::AcqRel);
        let slot = &self.slots[(at % RING as u64) as usize];
        slot.store(Some(Arc::new(Kept {
            slow,
            programs,
            frames,
        })));
    }

    fn remembered(&self) -> Vec<Arc<Kept>> {
        let mut kept: Vec<Arc<Kept>> = self
            .slots
            .iter()
            .filter_map(ArcSwapOption::load_full)
            .collect();
        kept.sort_unstable_by_key(|kept| kept.slow.height);
        kept
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Started {
    pub(crate) at_ms: u64,
    pub(crate) height: u64,
}

fn blob_store(usage: blob::Usage, lingering: blob::Lingering) -> BlobStore {
    BlobStore {
        segments: usage.segments,
        segment_bytes: usage.segment_bytes,
        live_bytes: usage.live_bytes,
        dead_bytes: usage.dead_bytes,
        records: usage.records,
        framed_files: usage.framed_files,
        framed_bytes: usage.framed_bytes,
        released_bytes: lingering.bytes,
        held_from: lingering.held_from,
    }
}

fn activity(standing: Standing) -> Activity {
    match standing {
        Standing::Opening => Activity::Opening,
        Standing::Open(Indexed { from, height }) => Activity::Open { from, height },
        Standing::Failed(why) => Activity::Failed { why },
    }
}

fn halo_linked(linked: ::halo::Linked) -> HaloLinked {
    HaloLinked {
        key: hex::encode(linked.key.as_ref()),
        member: linked.member,
        path: match linked.path {
            ::halo::Path::Direct => "direct",
            ::halo::Path::Relayed => "relayed",
            ::halo::Path::Introduced => "introduced",
        }
        .to_owned(),
        since_ms: linked.since_ms,
    }
}

impl<E: Context> Daemon<E> {
    /// The slow blocks `/v1/health` names, as `/v1/tells/slow_blocks` tells them.
    pub(crate) fn slow_blocks(&self, asked: &SlowBlocksAsk) -> Result<SlowBlocksPage> {
        let view = self.view()?;
        let remembered = self.slowed.remembered();
        let page = SlowBlocksPage {
            observed_at_ms: self.now(),
            node_started_at_ms: self.started.at_ms,
            node_started_at_height: self.started.height,
            tip_height: view.tip().height,
            block_time_ms: view.block_time.as_millis() as u64,
            oldest_remembered: remembered.first().map(|kept| kept.slow.height),
            ..SlowBlocksPage::default()
        };
        Ok(page.of(asked, remembered.iter().map(|kept| &kept.slow)))
    }

    pub(crate) async fn health(&self, asked: Asked) -> Result<std::result::Result<Health, String>> {
        let view = self.view()?;
        let tip = read_tip(view.tip().height, self.history.span())?;
        let roles: BTreeMap<String, String> = view
            .source()
            .roles()
            .iter()
            .map(|(role, program)| (role.to_owned(), program.clone()))
            .collect();
        let wanted = asked.counted.as_ref();
        if let Some(program) = wanted.and_then(|wanted| wanted.program.as_deref()) {
            let runs = view.source().code(program).is_some();
            let is_the_kernels = abi::KERNEL_NAMES
                .iter()
                .any(|(kernel, shown)| [*kernel, *shown].contains(&program));
            let counted = self.every.names(program) || self.asked.names(program);
            let is_known = runs || is_the_kernels || counted;
            if !is_known {
                return Ok(Err(format!(
                    "program={program}: no program runs under that name, and none has since the node started"
                )));
            }
        }
        let since = asked
            .since
            .unwrap_or(tip.saturating_sub(self.network.epoch_length));
        if since > tip {
            return Ok(Err(format!("since {since} is past the tip {}", tip)));
        }
        let Some(newest) = self.head(tip).await? else {
            return Err(Error::Corrupt(format!(
                "the node keeps no summary of its tip {}",
                tip
            )));
        };
        let Some(from) = self.head(since).await? else {
            return Ok(Err(format!("the node keeps no block at {since}")));
        };
        let oldest = match judged_from(since, tip, view.paced_since) {
            judged if judged == since => from,
            judged => self.head(judged).await?.unwrap_or(from),
        };
        let members = self
            .network()
            .await?
            .members
            .into_iter()
            .map(|row| Member {
                key: hex::encode(row.key),
                signed: row.signed,
            })
            .collect();
        let now_ms = self.now();
        let block_time_ms = view.block_time.as_millis() as u64;
        let remembered = self.slowed.remembered();
        let before = remembered.partition_point(|kept| kept.slow.height < since);
        let answered = &remembered[before..];
        let slow = answered.iter().map(|kept| kept.slow.clone()).collect();
        let programs = spent(answered);
        let frames = most(answered);
        let store = self.blobs.store().clone();
        let kept = move || Ok::<_, blob::Error>((store.usage()?, store.retention().lingering()));
        let (usage, lingering) = crate::offload(kept).await??;
        let weighed = wanted.filter(|wanted| wanted.lists.contains(&List::Stored));
        let stored = match weighed.cloned() {
            Some(wanted) => {
                let view = view.clone();
                let weigh = move || crate::storage::by_program(&view, &wanted);
                Some(crate::offload(weigh).await??)
            }
            None => None,
        };
        Ok(Ok(Health {
            network: self.descriptor.network.clone(),
            node: hex::encode(&self.identity),
            contract: NODE_CONTRACT,
            build: Build {
                commit: node_home::build_commit().map(str::to_owned),
                started_ms: self.started.at_ms,
                started_at: self.started.height,
            },
            now_ms,
            block_time_ms,
            epoch_length: self.network.epoch_length,
            tip: Tipped {
                height: newest.height,
                time_ms: newest.time,
                age_ms: now_ms.saturating_sub(newest.time),
                epoch: self.network.epoch_after(newest.height),
            },
            rate: rate(oldest, newest.height, now_ms, block_time_ms),
            slow,
            programs,
            frames,
            remembered: tally(&remembered),
            applied: self.every.told(wanted),
            queried: self.asked.told(),
            queries: wanted.and_then(|wanted| self.asked.told_by_kind(wanted)),
            routes: wanted
                .filter(|wanted| wanted.lists.contains(&List::Routes))
                .map(|_| self.spending.told()),
            stored,
            memory: held(view.source().most_held()),
            members,
            halo: self.halo.connected().into_iter().map(halo_linked).collect(),
            roles,
            blob_store: blob_store(usage, lingering),
            requests: self.loans.under_way(),
            activity: Some(activity(self.activity.standing())),
        }))
    }
}

fn read_tip(published: u64, recorded: Option<(u64, u64)>) -> Result<u64> {
    let Some((_, newest)) = recorded else {
        return Err(Error::Corrupt("the node keeps no block summary".to_owned()));
    };
    Ok(newest.min(published))
}

fn judged_from(since: u64, tip: u64, paced_since: u64) -> u64 {
    let last_of_the_pace_before = paced_since.saturating_sub(1);
    since.max(last_of_the_pace_before.min(tip))
}

fn rate(oldest: Head, tip: u64, now_ms: u64, block_time_ms: u64) -> Rate {
    let blocks = tip.saturating_sub(oldest.height);
    let seconds = now_ms.saturating_sub(oldest.time) as f64 / 1000.0;
    let per_s = |blocks: u64| (seconds > 0.0).then(|| blocks as f64 / seconds);
    let blocks_per_s = per_s(blocks);
    let floor = RATE_FLOOR_SHARE * 1000.0 / block_time_ms as f64;
    let with_the_next = per_s(blocks.saturating_add(1));
    let below_floor = with_the_next.is_some_and(|per_s| per_s < floor);
    Rate {
        since: oldest.height,
        blocks,
        seconds,
        blocks_per_s,
        floor,
        below_floor,
    }
}

fn held(most: BTreeMap<String, u64>) -> Vec<Held> {
    let mut held: Vec<Held> = most
        .into_iter()
        .map(|(program, most_bytes)| Held {
            program,
            most_bytes,
        })
        .collect();
    held.sort_by_key(|row| Reverse(row.most_bytes));
    held
}

fn spent(answered: &[Arc<Kept>]) -> Vec<Spent> {
    let mut programs: BTreeMap<&str, Ran> = BTreeMap::new();
    for (program, ran) in answered.iter().flat_map(|kept| &kept.programs) {
        programs.entry(program.as_str()).or_default().add(ran);
    }
    let mut spent: Vec<Spent> = programs
        .into_iter()
        .map(|(program, ran)| Spent {
            program: program.to_owned(),
            own_ms: ms(ran.own),
            state_ms: ms(ran.state),
            blobs_ms: ms(ran.blobs),
            queries_ms: ms(ran.queries),
            loading_ms: ms(ran.loading),
            parking_ms: ms(ran.parking),
            instances_ms: ms(ran.instances),
        })
        .collect();
    spent.sort_by_key(|row| {
        let waited = row.state_ms + row.blobs_ms + row.queries_ms + row.loading_ms + row.parking_ms;
        Reverse(row.own_ms + row.instances_ms + waited)
    });
    spent
}

fn most(answered: &[Arc<Kept>]) -> Vec<Framed> {
    let mut frames = Frames::new();
    for (kind, framed) in answered.iter().flat_map(|kept| &kept.frames) {
        frames.entry(kind.clone()).or_default().add(framed);
    }
    let mut most = crate::work::framed(frames.iter());
    most.truncate(MOST_KINDS);
    most
}

fn tally(remembered: &[Arc<Kept>]) -> Remembered {
    let mut programs: BTreeMap<&str, (u64, u64, u64)> = BTreeMap::new();
    for slowest in remembered
        .iter()
        .filter_map(|kept| kept.slow.slowest.as_ref())
    {
        let (blocks, max, sum) = programs.entry(slowest.program.as_str()).or_default();
        *blocks += 1;
        *max = (*max).max(slowest.ms);
        *sum += slowest.ms;
    }
    let mut by_program: Vec<ByProgram> = programs
        .into_iter()
        .map(|(program, (blocks, max_ms, sum_ms))| ByProgram {
            program: program.to_owned(),
            blocks,
            max_ms,
            sum_ms,
        })
        .collect();
    by_program.sort_by_key(|row| Reverse(row.sum_ms));
    Remembered {
        blocks: remembered.len() as u64,
        from: remembered.first().map(|kept| kept.slow.height),
        by_program,
    }
}

/// What a request asks of the answer: the slow blocks from a height on, and what of every block's
/// work is told by kind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Asked {
    pub(crate) since: Option<u64>,
    pub(crate) counted: Option<Wanted>,
}

impl Asked {
    pub(crate) fn read(query: Vec<(String, String)>) -> std::result::Result<Asked, String> {
        let (mut since, mut lists, mut program) = (None, None, None);
        for (name, value) in query {
            match name.as_str() {
                "since" => since = Some(height_in(&value)?),
                "counted" => lists = Some(lists_in(&value)?),
                "program" => program = Some(value),
                _ => {
                    return Err(format!(
                        "{name}={value}: /v1/health takes since=<height>, counted=<lists> and program=<name>"
                    ));
                }
            }
        }
        let counted = match (lists, program) {
            (Some(lists), program) => Some(Wanted { lists, program }),
            (None, None) => None,
            (None, Some(program)) => {
                return Err(format!(
                    "program={program} narrows the lists counted=<lists> asks for, and none is asked for"
                ));
            }
        };
        Ok(Asked { since, counted })
    }
}

fn lists_in(names: &str) -> std::result::Result<BTreeSet<List>, String> {
    let list = |name: &str| match name {
        "frames" => Ok(List::Frames),
        "runs" => Ok(List::Runs),
        "questions" => Ok(List::Questions),
        "tables" => Ok(List::Tables),
        "queries" => Ok(List::Queries),
        "routes" => Ok(List::Routes),
        "stored" => Ok(List::Stored),
        _ => Err(format!(
            "counted={names}: the lists are frames, runs, questions, tables, queries, routes and stored, with commas between"
        )),
    };
    names.split(',').map(list).collect()
}

fn height_in(height: &str) -> std::result::Result<u64, String> {
    height
        .parse()
        .map_err(|_| format!("since={height} is no height"))
}

pub(crate) fn answered(health: &Health) -> Response {
    match serde_json::to_vec(health) {
        Ok(body) => json(StatusCode::OK, body),
        Err(error) => refused(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

pub(crate) fn unread(error: &Error) -> Response {
    let status = match error {
        Error::Full => StatusCode::TOO_MANY_REQUESTS,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    refused(status, error.to_string())
}

pub(crate) fn refused(status: StatusCode, error: String) -> Response {
    let body = serde_json::json!(Refused { error })
        .to_string()
        .into_bytes();
    json(status, body)
}

fn json(status: StatusCode, body: Vec<u8>) -> Response {
    (status, [(header::CONTENT_TYPE, "application/json")], body).into_response()
}

#[cfg(test)]
mod tests {
    use host::clock::Came;

    use super::*;
    use crate::wire::health::{Call, Kind};

    #[test]
    fn the_blob_store_answers_what_it_takes_what_was_released_and_from_when_it_is_held() {
        let usage = blob::Usage {
            segments: 2,
            segment_bytes: 32,
            live_bytes: 10,
            dead_bytes: 20,
            records: 3,
            framed_files: 1,
            framed_bytes: 7,
        };
        let lingering = blob::Lingering {
            bytes: 9,
            held_from: Some(41),
        };
        assert_eq!(
            serde_json::to_value(blob_store(usage, lingering)).unwrap(),
            serde_json::json!({
                "segments": 2,
                "segment_bytes": 32,
                "live_bytes": 10,
                "dead_bytes": 20,
                "records": 3,
                "framed_files": 1,
                "framed_bytes": 7,
                "released_bytes": 9,
                "held_from": 41,
            })
        );
    }

    fn slow(height: u64, slowest: Option<(&str, u64)>) -> Slow {
        Slow {
            height,
            total_ms: 1,
            behind_ms: 0,
            commands: 0,
            commands_ms: 0,
            executing_ms: 0,
            committing_ms: 0,
            releasing_ms: 0,
            verifying_ms: 0,
            publishing_ms: 0,
            recording_ms: 0,
            proposer_ms: 0,
            history_ms: 0,
            receipting_ms: 0,
            seating_ms: 0,
            snapshot_ms: 0,
            slowest: slowest.map(|(program, ms)| Slowest {
                ms,
                program: program.to_owned(),
                position: 0,
                tx: String::new(),
            }),
            commit_step: None,
            execute_step: None,
            scheduled: None,
            inside: Inside::default(),
        }
    }

    fn kept(slow: Slow) -> Arc<Kept> {
        Arc::new(Kept {
            slow,
            programs: BTreeMap::new(),
            frames: Frames::new(),
        })
    }

    #[test]
    fn the_slow_blocks_answered_sum_each_programs_time_by_what_it_went_to_most_first() {
        let own = |us: u64| Ran {
            own: std::time::Duration::from_micros(us),
            ..Ran::default()
        };
        let reads = Ran {
            state: std::time::Duration::from_millis(30),
            ..own(1_600)
        };
        let blocks = [
            BTreeMap::from([
                ("harness".to_owned(), own(20_000)),
                ("$reads".into(), reads),
            ]),
            BTreeMap::from([("$reads".to_owned(), own(1_600))]),
        ];
        let answered: Vec<Arc<Kept>> = blocks
            .into_iter()
            .map(|programs| {
                Arc::new(Kept {
                    slow: slow(3, None),
                    programs,
                    frames: Frames::new(),
                })
            })
            .collect();
        let told = serde_json::to_value(spent(&answered)).unwrap();
        assert_eq!(
            told,
            serde_json::json!([
                {
                    "program": "kernel/reads",
                    "own_ms": 3,
                    "state_ms": 30,
                    "blobs_ms": 0,
                    "queries_ms": 0,
                    "loading_ms": 0,
                    "parking_ms": 0,
                    "instances_ms": 0,
                },
                {
                    "program": "harness",
                    "own_ms": 20,
                    "state_ms": 0,
                    "blobs_ms": 0,
                    "queries_ms": 0,
                    "loading_ms": 0,
                    "parking_ms": 0,
                    "instances_ms": 0,
                },
            ])
        );
    }

    #[test]
    fn the_slow_blocks_answered_name_the_twenty_kinds_of_frame_that_took_most() {
        let kind = |tag: u64| {
            Arc::new(Kind {
                program: Some("chat".to_owned()),
                call: Call::Op,
                name: format!("op_{tag}"),
            })
        };
        let framed = |tag: u64| host::clock::Framed {
            frames: 1,
            spent: std::time::Duration::from_micros(tag),
            ..host::clock::Framed::default()
        };
        let block = || {
            let kinds = (1..=30).map(|tag| ((Came::Booked, kind(tag)), framed(tag)));
            Arc::new(Kept {
                slow: slow(3, None),
                programs: BTreeMap::new(),
                frames: kinds.collect(),
            })
        };
        let told: Vec<(String, u64, u64)> = most(&[block(), block()])
            .into_iter()
            .map(|row| (row.kind.name, row.frames, row.us))
            .collect();
        assert_eq!(told.len(), MOST_KINDS);
        assert_eq!(told[0], ("op_30".to_owned(), 2, 60));
        assert_eq!(told[19], ("op_11".to_owned(), 2, 22));
    }

    #[test]
    fn the_ring_remembers_the_newest_slow_blocks_as_many_as_the_log_ring_holds_lines() {
        let slowed = Slowed::new();
        let kept = RING as u64 + 3;
        for height in (0..kept).rev() {
            slowed.keep(slow(height, None), BTreeMap::new(), Frames::new());
        }
        let remembered = slowed.remembered();
        assert_eq!(remembered.len(), RING);
        let heights: Vec<u64> = remembered.iter().map(|kept| kept.slow.height).collect();
        let expected: Vec<u64> = (0..RING as u64).collect();
        assert_eq!(heights, expected, "the newest kept, in height order");
    }

    #[test]
    fn an_activity_index_that_did_not_open_is_named_with_its_reason() {
        let failed = activity(Standing::Failed("the disk is full".to_owned()));
        let told = serde_json::to_value(failed).unwrap();
        let expected = serde_json::json!({ "state": "failed", "why": "the disk is full" });
        assert_eq!(told, expected);
    }

    #[test]
    fn the_tip_read_is_the_newest_recorded_block_while_the_published_one_is_not_recorded_yet() {
        assert_eq!(
            read_tip(7, Some((0, 6))).unwrap(),
            6,
            "published, and its summary not written yet"
        );
        assert_eq!(read_tip(7, Some((0, 7))).unwrap(), 7);
        assert_eq!(read_tip(7, Some((3, 9))).unwrap(), 7);
        assert!(read_tip(7, None).is_err(), "no summary at all is corrupt");
    }

    #[test]
    fn the_rate_counts_blocks_up_to_now_and_a_stall_falls_below_the_floor() {
        let oldest = Head {
            height: 10,
            id: [0; 32],
            time: 1_000,
        };
        let steady = rate(oldest, 20, 11_000, 1_000);
        assert_eq!(
            steady,
            Rate {
                since: 10,
                blocks: 10,
                seconds: 10.0,
                blocks_per_s: Some(1.0),
                floor: 0.7,
                below_floor: false,
            }
        );
        let stalled = rate(oldest, 20, 31_000, 1_000);
        assert_eq!(stalled.blocks_per_s, Some(10.0 / 30.0));
        assert!(stalled.below_floor);
        let quarter = rate(oldest, 20, 11_000, 250);
        assert_eq!(quarter.floor, 2.8);
        assert!(
            quarter.below_floor,
            "a quarter-second cadence floors at 2.8"
        );
        let unmeasured = rate(oldest, 10, 1_000, 1_000);
        assert_eq!(unmeasured.blocks_per_s, None);
        assert!(!unmeasured.below_floor);
    }

    #[test]
    fn a_window_is_judged_only_by_the_pace_its_blocks_ran_at() {
        let founded = 0;
        assert_eq!(judged_from(40, 100, founded), 40);
        let voted = 91;
        assert_eq!(
            judged_from(40, 100, voted),
            90,
            "from the last block of the pace before"
        );
        assert_eq!(judged_from(95, 100, voted), 95);
        let closing_block = 90;
        assert_eq!(judged_from(40, closing_block, voted), closing_block);
        let last_of_the_pace_before = Head {
            height: 90,
            id: [0; 32],
            time: 90_000,
        };
        let begins = |tip, now_ms| rate(last_of_the_pace_before, tip, now_ms, 500);
        assert!(
            !begins(90, 90_400).below_floor,
            "its first block is being made"
        );
        assert!(!begins(91, 90_950).below_floor);
        assert!(!begins(100, 95_100).below_floor);
        assert!(begins(90, 91_000).below_floor, "its first block is late");
        assert!(
            begins(100, 100_000).below_floor,
            "ten blocks at the pace before"
        );
    }

    #[test]
    fn slow_blocks_tally_by_their_slowest_program_most_time_first() {
        let remembered: Vec<Arc<Kept>> = [
            slow(3, Some(("chat", 50))),
            slow(4, Some(("harness", 400))),
            slow(5, None),
            slow(6, Some(("chat", 20))),
            slow(7, Some(("harness", 100))),
        ]
        .into_iter()
        .map(kept)
        .collect();
        let tallied = tally(&remembered);
        assert_eq!(
            tallied,
            Remembered {
                blocks: 5,
                from: Some(3),
                by_program: vec![
                    ByProgram {
                        program: "harness".into(),
                        blocks: 2,
                        max_ms: 400,
                        sum_ms: 500,
                    },
                    ByProgram {
                        program: "chat".into(),
                        blocks: 2,
                        max_ms: 50,
                        sum_ms: 70,
                    },
                ],
            }
        );
        assert_eq!(
            tally(&[]),
            Remembered {
                blocks: 0,
                from: None,
                by_program: Vec::new(),
            }
        );
    }

    #[test]
    fn a_kernel_namespace_answers_by_its_kernel_name_and_tallies_by_its_own_id() {
        let mut kernel = slow(3, Some(("$reads", 50)));
        kernel.commit_step = Some(Step {
            step: "merkleize".into(),
            program: Some("$blobs".into()),
            ms: 1,
        });
        let remembered: Vec<Arc<Kept>> = [kernel, slow(4, Some(("kernel/reads", 40)))]
            .into_iter()
            .map(kept)
            .collect();
        let answered = serde_json::to_value(&remembered[0].slow).unwrap();
        assert_eq!(answered["slowest"]["program"], "kernel/reads");
        assert_eq!(answered["commit_step"]["program"], "kernel/blobs");
        let tallied = serde_json::to_value(tally(&remembered)).unwrap();
        assert_eq!(tallied["by_program"][0]["program"], "kernel/reads");
        assert_eq!(tallied["by_program"][0]["max_ms"], 50);
        assert_eq!(tallied["by_program"][0]["sum_ms"], 50);
        assert_eq!(tallied["by_program"][1]["max_ms"], 40);
        assert_eq!(tallied["by_program"][1]["sum_ms"], 40);
    }

    #[test]
    fn a_request_asks_for_a_height_and_the_counts_and_anything_else_is_refused() {
        let read = |query: &str| {
            let uri = format!("/v1/health?{query}").parse().unwrap();
            Asked::read(axum::extract::Query::try_from_uri(&uri).unwrap().0)
        };
        let asked = |since, counted| Ok(Asked { since, counted });
        let wanted = |lists: &[List], program: Option<&str>| {
            Some(Wanted {
                lists: lists.iter().copied().collect(),
                program: program.map(str::to_owned),
            })
        };
        assert_eq!(read(""), asked(None, None));
        assert_eq!(read("since=42"), asked(Some(42), None));
        let tables = wanted(&[List::Tables], None);
        assert_eq!(read("counted=tables"), asked(None, tables));
        let queries = wanted(&[List::Queries], None);
        assert_eq!(read("counted=queries"), asked(None, queries));
        let routes = wanted(&[List::Routes], None);
        assert_eq!(read("counted=routes"), asked(None, routes));
        let stored = wanted(&[List::Stored], None);
        assert_eq!(read("counted=stored"), asked(None, stored));
        for all in [
            "since=42&program=pond/chat&counted=runs,frames",
            "since=42&program=pond%2Fchat&counted=runs%2Cframes",
        ] {
            let two_of_chat = wanted(&[List::Frames, List::Runs], Some("pond/chat"));
            assert_eq!(read(all), asked(Some(42), two_of_chat), "{all}");
        }
        let refused = |query| read(query).unwrap_err();
        assert!(refused("since=x").contains("is no height"));
        assert!(refused("from=1").contains("takes since="));
        assert!(refused("since=1&x=2").contains("x=2"));
        assert!(refused("counted=true").contains("the lists are frames"));
        assert!(refused("counted=").contains("the lists are frames"));
        assert!(refused("program=chat").contains("none is asked for"));
    }
}
