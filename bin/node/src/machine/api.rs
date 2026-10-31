//! The run API a machine serves on its loopback address to the egress halo node beside it: start a
//! run, wait on it as a stream of notes and its end, read where it stands, stop it, and let go of
//! its end. Every call carries the machine's secret; egress's request id names who sent it.
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path as Named, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures::Stream;
use serde_json::{Value, json};
use tokio::sync::{oneshot, watch};

use super::Offered;
use super::backend::{self, Workload};
use super::decide::{self, Ending, Phase};

pub const SECRET: &str = "ducktape-machine";
const REQUEST: &str = "ducktape-request";

pub struct Held {
    pub requester: u64,
    pub placement: (u64, u32),
    pub log: PathBuf,
    pub hold: bool,
    pub forget: AtomicBool,
    pub phase: watch::Receiver<Phase>,
    pub stop: Mutex<Option<oneshot::Sender<Ending>>>,
    pub meter: Arc<super::meter::Meter>,
}

pub type Runs = Mutex<BTreeMap<String, Arc<Held>>>;

struct Refused(StatusCode, String);

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        (self.0, axum::Json(json!({ "error": self.1 }))).into_response()
    }
}

pub fn router(offered: Arc<Offered>) -> Router {
    Router::new()
        .route("/v1/runs", post(started))
        .route("/v1/runs/{name}/wait", get(waited))
        .route("/v1/runs/{name}", get(read).delete(stopped))
        .with_state(offered)
}

fn vouched(offered: &Offered, headers: &HeaderMap) -> Result<u64, Refused> {
    let given = headers
        .get(SECRET)
        .map(|value| value.as_bytes())
        .unwrap_or_default();
    if !same(given, &offered.shared.secret) {
        return Err(Refused(
            StatusCode::UNAUTHORIZED,
            "the machine's secret is missing or wrong".into(),
        ));
    }
    headers
        .get(REQUEST)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| {
            Refused(
                StatusCode::BAD_REQUEST,
                format!("no {REQUEST} header names the egress request"),
            )
        })
}

fn same(given: &[u8], secret: &[u8]) -> bool {
    let differs = given
        .iter()
        .zip(secret)
        .fold(0u8, |differs, (given, secret)| differs | (given ^ secret));
    given.len() == secret.len() && differs == 0
}

async fn sender(offered: &Offered, request: u64) -> Result<u64, Refused> {
    let asked = json!({ "sender": { "id": request } });
    let reply = offered
        .shared
        .talk
        .egress_ask(asked)
        .await
        .map_err(unasked)?;
    reply["sender"].as_u64().ok_or_else(|| {
        Refused(
            StatusCode::FORBIDDEN,
            format!("egress names no sender of request {request}"),
        )
    })
}

async fn proven(
    offered: &Offered,
    vouching: &super::vouch::Vouching,
    claim: &super::vouch::Claim,
) -> Result<(), Refused> {
    let made = made(offered, claim.egress).await?;
    vouching
        .vouch(&offered.shared.talk.client, claim, made)
        .await
        .map_err(|why| Refused(StatusCode::FORBIDDEN, why))
}

async fn made(offered: &Offered, request: u64) -> Result<u64, Refused> {
    let asked = json!({ "request": { "id": request } });
    let reply = offered
        .shared
        .talk
        .egress_ask(asked)
        .await
        .map_err(unasked)?;
    reply["request"]["made"].as_u64().ok_or_else(|| {
        Refused(
            StatusCode::FORBIDDEN,
            format!("egress holds no open request {request}"),
        )
    })
}

fn unasked(error: String) -> Refused {
    Refused(
        StatusCode::BAD_GATEWAY,
        format!("egress was not asked: {error}"),
    )
}

async fn started(
    State(offered): State<Arc<Offered>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Refused> {
    let request = vouched(&offered, &headers)?;
    let requester = sender(&offered, request).await?;
    let asked = json!({ "placed": { "id": request } });
    let reply = offered
        .shared
        .talk
        .egress_ask(asked)
        .await
        .map_err(unasked)?;
    let placed = match reply["placed"].as_array().map(Vec::as_slice) {
        Some([request, attempt]) => request.as_u64().zip(attempt.as_u64()),
        _ => None,
    };
    let Some((placement, attempt)) = placed else {
        return Err(Refused(
            StatusCode::CONFLICT,
            format!(
                "request {request} was not placed through resources, so no run of it is reported"
            ),
        ));
    };
    let body: Value = serde_json::from_slice(&body).map_err(|error| {
        Refused(
            StatusCode::BAD_REQUEST,
            format!("the body is no JSON: {error}"),
        )
    })?;
    let workload =
        Workload::read(&body).map_err(|error| Refused(StatusCode::BAD_REQUEST, error))?;
    if let Some(why) = offered.refuses(&workload) {
        return Err(Refused(StatusCode::UNPROCESSABLE_ENTITY, why));
    }
    let name = decide::run_name(&offered.machine.name, &offered.tag, request);
    let (phase, heard) = watch::channel(Phase::Placing);
    let (stop, stopping) = oneshot::channel();
    let log = offered
        .shared
        .work
        .join(&offered.machine.name)
        .join(&name)
        .join("log");
    let hold = workload.hold;
    let attempt = u32::try_from(attempt).unwrap_or(u32::MAX);
    let held = Arc::new(Held {
        requester,
        placement: (placement, attempt),
        log,
        hold,
        forget: AtomicBool::new(false),
        phase: heard,
        stop: Mutex::new(Some(stop)),
        meter: Arc::new(super::meter::Meter::new()),
    });
    let kept = held.clone();
    let fresh = offered
        .runs
        .lock()
        .map_err(|_| {
            Refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the machine's runs are poisoned".into(),
            )
        })?
        .insert(name.clone(), held)
        .is_none();
    if !fresh {
        return Err(Refused(
            StatusCode::CONFLICT,
            format!("run {name} is already there"),
        ));
    }
    let claim = super::vouch::Claim {
        egress: request,
        requester,
        placement: (placement, attempt),
    };
    let mut unanswered = Unanswered {
        offered: &offered,
        name: &name,
        answered: false,
    };
    let mut stopping = stopping;
    if let Some(vouching) = &offered.shared.vouching {
        let vouched = tokio::select! {
            vouched = proven(&offered, vouching, &claim) => vouched,
            _ = &mut stopping => Err(Refused(
                StatusCode::CONFLICT,
                "the run was stopped while its request was vouched for".into(),
            )),
        };
        vouched?;
    }
    unanswered.answered = true;
    tokio::spawn(
        offered
            .clone()
            .ran(name.clone(), workload, claim, phase, stopping, kept),
    );
    let made = json!({ "run": { "name": name, "requester": requester, "placement": [placement, attempt] } });
    Ok((StatusCode::CREATED, axum::Json(made)).into_response())
}

struct Unanswered<'a> {
    offered: &'a Offered,
    name: &'a str,
    answered: bool,
}

impl Drop for Unanswered<'_> {
    fn drop(&mut self) {
        if self.answered {
            return;
        }
        if let Ok(mut runs) = self.offered.runs.lock() {
            runs.remove(self.name);
        }
    }
}

fn held(offered: &Offered, name: &str) -> Result<Arc<Held>, Refused> {
    let runs = offered.runs.lock().map_err(|_| {
        Refused(
            StatusCode::INTERNAL_SERVER_ERROR,
            "the machine's runs are poisoned".into(),
        )
    })?;
    runs.get(name).cloned().ok_or_else(|| {
        Refused(
            StatusCode::NOT_FOUND,
            format!("run {name} is not on this machine"),
        )
    })
}

async fn waited(
    State(offered): State<Arc<Offered>>,
    Named(name): Named<String>,
    Query(asked): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, Refused> {
    vouched(&offered, &headers)?;
    let held = held(&offered, &name)?;
    let seconds = asked
        .get("every")
        .and_then(|every| every.parse::<u64>().ok());
    let every = match seconds.filter(|seconds| *seconds > 0) {
        Some(seconds) => Duration::from_secs(seconds),
        None => Duration::from_millis(offered.shared.alive_ms),
    };
    let stream = heard(name.clone(), held.phase.clone(), every, held.log.clone());
    let ended = futures::StreamExt::chain(
        stream,
        futures::stream::once(async move {
            if !held.hold
                && let Ok(mut runs) = offered.runs.lock()
            {
                runs.remove(&name);
            }
            None
        }),
    );
    Ok(Sse::new(futures::StreamExt::filter_map(
        ended,
        |told| async move { told },
    )))
}

async fn read(
    State(offered): State<Arc<Offered>>,
    Named(name): Named<String>,
    headers: HeaderMap,
) -> Result<Response, Refused> {
    vouched(&offered, &headers)?;
    let held = held(&offered, &name)?;
    let now = held.phase.borrow().clone();
    let (event, said) = decide::note(&name, &now).unwrap_or(("note", Value::Null));
    Ok(axum::Json(json!({ "event": event, "data": said })).into_response())
}

fn heard(
    name: String,
    phase: watch::Receiver<Phase>,
    every: Duration,
    log: PathBuf,
) -> impl Stream<Item = Option<Result<Event, Infallible>>> {
    let first = Some(phase.borrow().clone());
    futures::stream::unfold((phase, first, false), move |(mut phase, now, over)| {
        let name = name.clone();
        let log = log.clone();
        async move {
            if over {
                return None;
            }
            let seen = match now {
                Some(seen) => Some(seen),
                None => tokio::select! {
                    changed = phase.changed() => match changed {
                        Ok(()) => Some(phase.borrow_and_update().clone()),
                        Err(_) => Some(Phase::Ended(decide::Ended {
                            outcome: decide::Outcome::Errored,
                            line: "the machine let go of the run".into(),
                            exit_code: None,
                            kept: None,
                            outputs: None,
                            tail: String::new(),
                        })),
                    },
                    () = tokio::time::sleep(every) => None,
                },
            };
            let Some(seen) = seen else {
                let alive = Event::default()
                    .event("alive")
                    .data(json!({ "run": name, "log": progress(log).await }).to_string());
                return Some((Some(Ok(alive)), (phase, None, false)));
            };
            let ends = matches!(seen, Phase::Ended(_));
            let (event, said) = decide::note(&name, &seen)?;
            let told = Event::default().event(event).data(said.to_string());
            Some((Some(Ok(told)), (phase, None, ends)))
        }
    })
}

async fn progress(log: PathBuf) -> Value {
    let read = tokio::task::spawn_blocking(move || backend::log_end(&log)).await;
    match read {
        Ok(Ok((bytes, end))) => json!({ "bytes": bytes, "line": decide::last_line(&end) }),
        Ok(Err(error)) => json!({ "error": error.to_string() }),
        Err(error) => json!({ "error": error.to_string() }),
    }
}

async fn stopped(
    State(offered): State<Arc<Offered>>,
    Named(name): Named<String>,
    headers: HeaderMap,
) -> Result<Response, Refused> {
    let request = vouched(&offered, &headers)?;
    let held = held(&offered, &name)?;
    let caller = sender(&offered, request).await?;
    if caller != held.requester {
        return Err(Refused(
            StatusCode::FORBIDDEN,
            format!(
                "run {name} is account {}'s, and only it stops the run",
                held.requester
            ),
        ));
    }
    let log = held.log.clone();
    let read = tokio::task::spawn_blocking(move || backend::log_end(&log)).await;
    let tail = match read {
        Ok(Ok((_, end))) => decide::tail(&end),
        _ => String::new(),
    };
    held.forget.store(true, Ordering::SeqCst);
    let ended = match &*held.phase.borrow() {
        Phase::Ended(ended) => Some(ended.tail.clone()),
        _ => None,
    };
    if let Some(tail) = ended {
        if let Ok(mut runs) = offered.runs.lock() {
            runs.remove(&name);
        }
        let forgotten = json!({ "run": name, "forgotten": true, "tail": tail });
        return Ok(axum::Json(forgotten).into_response());
    }
    let stop = held
        .stop
        .lock()
        .map_err(|_| {
            Refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the run's stop is poisoned".into(),
            )
        })?
        .take();
    if let Some(stop) = stop {
        let _ = stop.send(Ending::Stopped);
    }
    Ok((
        StatusCode::ACCEPTED,
        axum::Json(json!({ "run": name, "stopping": true, "tail": tail })),
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use futures::StreamExt as _;

    use super::*;

    #[test]
    fn the_secret_matches_only_whole() {
        assert!(same(b"abc", b"abc"));
        assert!(!same(b"ab", b"abc"));
        assert!(!same(b"abd", b"abc"));
        assert!(!same(b"", b"abc"));
    }

    #[tokio::test]
    async fn a_wait_hears_the_phase_now_each_change_and_ends_after_the_end() {
        let (phase, heard_phase) = watch::channel(Phase::Running);
        let mut stream = Box::pin(heard(
            "r-0000-1".into(),
            heard_phase,
            Duration::from_secs(3600),
            PathBuf::from("/nowhere/log"),
        ));
        let first = stream.next().await.unwrap().unwrap().unwrap();
        assert!(format!("{first:?}").contains("is running"));
        phase.send(Phase::Keeping).unwrap();
        let keeping = stream.next().await.unwrap().unwrap().unwrap();
        assert!(format!("{keeping:?}").contains("keeps its log"));
        phase
            .send(Phase::Ended(decide::Ended {
                outcome: decide::Outcome::Passed,
                line: "exit code 0".into(),
                exit_code: Some(0),
                kept: None,
                outputs: None,
                tail: String::new(),
            }))
            .unwrap();
        let end = stream.next().await.unwrap().unwrap().unwrap();
        assert!(format!("{end:?}").contains("ended"));
        assert!(stream.next().await.is_none());
    }

    #[tokio::test]
    async fn an_alive_beat_names_the_logs_size_and_last_line_or_why_it_was_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        std::fs::write(&log, "one\ntwo\n").unwrap();
        let (_phase, heard_phase) = watch::channel(Phase::Running);
        let mut stream = Box::pin(heard(
            "r".into(),
            heard_phase,
            Duration::from_millis(1),
            log,
        ));
        let _running = stream.next().await.unwrap().unwrap().unwrap();
        let alive = format!("{:?}", stream.next().await.unwrap().unwrap().unwrap());
        assert!(
            alive.contains("alive") && alive.contains("\\\"bytes\\\":8"),
            "{alive}"
        );
        assert!(alive.contains("\\\"line\\\":\\\"two\\\""), "{alive}");
        let unread = progress(dir.path().join("none")).await;
        assert!(unread["error"].is_string(), "{unread}");
    }
}
