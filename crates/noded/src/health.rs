// `/v1/health`: whether the chain is slow and why, in one JSON answer: the tip, the block rate up to
// now, the slow blocks, the build, members, roles, the blob store's live and dead bytes and whether
// the activity index opened.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arc_swap::ArcSwapOption;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::activity::Standing;
use crate::wire::activity::Indexed;
use crate::wire::health::{
    Activity, BlobStore, Build, ByProgram, HaloLinked, Member, Rate, Refused, Remembered, Tipped,
};
pub(crate) use crate::wire::health::{Health, Inside, Scheduled, Slow, Slowest, Step};
use crate::wire::{Head, NODE_CONTRACT};
use crate::{Context, Daemon, Error, Result};
use node_home::RING;

const RATE_FLOOR_SHARE: f64 = 0.7;

pub(crate) struct Slowed {
    slots: Box<[ArcSwapOption<Slow>]>,
    next: AtomicU64,
}

impl Slowed {
    pub(crate) fn new() -> Slowed {
        Slowed {
            slots: (0..RING).map(|_| ArcSwapOption::empty()).collect(),
            next: AtomicU64::new(0),
        }
    }

    pub(crate) fn keep(&self, slow: Slow) {
        let at = self.next.fetch_add(1, Ordering::AcqRel);
        let slot = &self.slots[(at % RING as u64) as usize];
        slot.store(Some(Arc::new(slow)));
    }

    fn remembered(&self) -> Vec<Arc<Slow>> {
        let mut kept: Vec<Arc<Slow>> = self
            .slots
            .iter()
            .filter_map(ArcSwapOption::load_full)
            .collect();
        kept.sort_unstable_by_key(|slow| slow.height);
        kept
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Started {
    pub(crate) at_ms: u64,
    pub(crate) height: u64,
}

fn blob_store(usage: blob::Usage) -> BlobStore {
    BlobStore {
        segments: usage.segments,
        segment_bytes: usage.segment_bytes,
        live_bytes: usage.live_bytes,
        dead_bytes: usage.dead_bytes,
        records: usage.records,
        framed_files: usage.framed_files,
        framed_bytes: usage.framed_bytes,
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
        }
        .to_owned(),
        since_ms: linked.since_ms,
    }
}

impl<E: Context> Daemon<E> {
    pub(crate) async fn health(
        &self,
        since: Option<u64>,
    ) -> Result<std::result::Result<Health, String>> {
        let view = self.view()?;
        let tip = read_tip(view.tip().height, self.history.span())?;
        let roles: BTreeMap<String, String> = view
            .source()
            .roles()
            .iter()
            .map(|(role, program)| (role.to_owned(), program.clone()))
            .collect();
        let since = since.unwrap_or(tip.saturating_sub(self.network.epoch_length));
        if since > tip {
            return Ok(Err(format!("since {since} is past the tip {}", tip)));
        }
        let Some(newest) = self.head(tip).await? else {
            return Err(Error::Corrupt(format!(
                "the node keeps no summary of its tip {}",
                tip
            )));
        };
        let Some(oldest) = self.head(since).await? else {
            return Ok(Err(format!("the node keeps no block at {since}")));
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
        let block_time_ms = self.network.cadence.block_time_ms();
        let remembered = self.slowed.remembered();
        let slow = remembered
            .iter()
            .filter(|slow| slow.height >= since)
            .map(|slow| (**slow).clone())
            .collect();
        let store = self.blobs.store().clone();
        let usage = crate::offload(move || store.usage()).await??;
        Ok(Ok(Health {
            network: self.descriptor.network.clone(),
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
            remembered: tally(&remembered),
            members,
            halo: self.halo.connected().into_iter().map(halo_linked).collect(),
            roles,
            blob_store: blob_store(usage),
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

fn rate(oldest: Head, tip: u64, now_ms: u64, block_time_ms: u64) -> Rate {
    let blocks = tip.saturating_sub(oldest.height);
    let seconds = now_ms.saturating_sub(oldest.time) as f64 / 1000.0;
    let blocks_per_s = (seconds > 0.0).then(|| blocks as f64 / seconds);
    let floor = RATE_FLOOR_SHARE * 1000.0 / block_time_ms as f64;
    let below_floor = blocks_per_s.is_some_and(|per_s| per_s < floor);
    Rate {
        since: oldest.height,
        blocks,
        seconds,
        blocks_per_s,
        floor,
        below_floor,
    }
}

fn tally(remembered: &[Arc<Slow>]) -> Remembered {
    let mut programs: BTreeMap<&str, (u64, u64, u64)> = BTreeMap::new();
    for slowest in remembered.iter().filter_map(|slow| slow.slowest.as_ref()) {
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
        from: remembered.first().map(|slow| slow.height),
        by_program,
    }
}

pub(crate) fn since(query: Option<&str>) -> std::result::Result<Option<u64>, String> {
    let Some(query) = query.filter(|query| !query.is_empty()) else {
        return Ok(None);
    };
    let Some(height) = query.strip_prefix("since=") else {
        return Err(format!("{query}: /v1/health takes since=<height> alone"));
    };
    height
        .parse()
        .map(Some)
        .map_err(|_| format!("since={height} is no height"))
}

pub(crate) fn answered(health: &Health) -> Response {
    match serde_json::to_vec(health) {
        Ok(body) => json(StatusCode::OK, body),
        Err(error) => refused(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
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
    use super::*;

    #[test]
    fn the_blob_store_answers_its_segments_live_and_dead_bytes_and_framed_files() {
        let usage = blob::Usage {
            segments: 2,
            segment_bytes: 32,
            live_bytes: 10,
            dead_bytes: 20,
            records: 3,
            framed_files: 1,
            framed_bytes: 7,
        };
        assert_eq!(
            serde_json::to_value(blob_store(usage)).unwrap(),
            serde_json::json!({
                "segments": 2,
                "segment_bytes": 32,
                "live_bytes": 10,
                "dead_bytes": 20,
                "records": 3,
                "framed_files": 1,
                "framed_bytes": 7,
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

    #[test]
    fn the_ring_remembers_the_newest_slow_blocks_as_many_as_the_log_ring_holds_lines() {
        let slowed = Slowed::new();
        let kept = RING as u64 + 3;
        for height in (0..kept).rev() {
            slowed.keep(slow(height, None));
        }
        let remembered = slowed.remembered();
        assert_eq!(remembered.len(), RING);
        let heights: Vec<u64> = remembered.iter().map(|slow| slow.height).collect();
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
    fn slow_blocks_tally_by_their_slowest_program_most_time_first() {
        let remembered: Vec<Arc<Slow>> = [
            slow(3, Some(("chat", 50))),
            slow(4, Some(("harness", 400))),
            slow(5, None),
            slow(6, Some(("chat", 20))),
            slow(7, Some(("harness", 100))),
        ]
        .into_iter()
        .map(Arc::new)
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
        let remembered: Vec<Arc<Slow>> = [kernel, slow(4, Some(("kernel/reads", 40)))]
            .into_iter()
            .map(Arc::new)
            .collect();
        let answered = serde_json::to_value(&*remembered[0]).unwrap();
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
    fn since_reads_one_height_and_refuses_anything_else() {
        assert_eq!(since(None), Ok(None));
        assert_eq!(since(Some("")), Ok(None));
        assert_eq!(since(Some("since=42")), Ok(Some(42)));
        assert!(since(Some("since=x")).unwrap_err().contains("is no height"));
        assert!(since(Some("from=1")).unwrap_err().contains("takes since="));
        assert!(since(Some("since=1&x=2")).is_err());
    }
}
