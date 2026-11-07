//! A service's endpoint wasm, run by the halo node a request is assigned to: each host call is
//! served only for a capability its endpoint needs and this node offers, its `http`, `secrets`,
//! `process` and `workdir` calls as awaits; a streamed request ends with its output's head.
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use abi::chain::Layer;
use abi::role::awaits::Ticket;
use abi::role::egress::{
    Answer, Capability, Delivery, Endpoint, HTTP, HTTP_NEXT, HTTP_OPEN, PROCESS, Query, Reply,
    Request, RequestRow, SECRETS, SecretAsk, StreamEnd, WORKDIR, http,
};
use abi::{
    Blob, BlobId, Cause, Env, HostOp, HostReply, Invocation, Origin, ProgramCall, ProgramId,
    Refusal, reason,
};
use futures::channel::mpsc;
use node_client::Client;
use node_home::egress::Wasm;
use runtime::{Code, Host, Limits, Ran, Runtime};

use super::call::{self, Blocks, Caller};
use super::desk::Called;
use super::lane::vouched::{self, keyed};
use super::station::Serving;
use super::traffic::Incoming;
use crate::{LightNode, Seek, Sought};

pub(crate) struct Runner {
    sources: Vec<Client>,
    light: Option<Arc<LightNode>>,
    loaded: Mutex<Option<Loaded>>,
}

struct Loaded {
    limits: (Option<u64>, Option<u64>),
    runtime: Runtime,
    codes: HashMap<BlobId, Code>,
}

struct Hosted<'a> {
    needs: &'a [Capability],
    client: &'a Client,
    id: u64,
    streams: bool,
    answers: &'a mpsc::UnboundedSender<(u64, Called)>,
    output: Option<Vec<u8>>,
    evented: bool,
    awaited: VecDeque<(Ticket, String, Vec<u8>)>,
    tickets: Ticket,
}

#[derive(Default)]
struct Streams {
    opened: u64,
    held: HashMap<u64, Incoming>,
}

fn needed(target: &str) -> Option<Capability> {
    match target {
        HTTP | HTTP_OPEN | HTTP_NEXT => Some(Capability::Http),
        SECRETS => Some(Capability::Secrets),
        PROCESS => Some(Capability::Process),
        WORKDIR => Some(Capability::Workdir),
        _ => None,
    }
}

fn refused(why: impl Into<String>) -> Called {
    Called::Whole(Answer::Failed(why.into()))
}

fn unserved(op: &HostOp) -> Refusal {
    let name = format!("{op:?}");
    let name = name
        .split([' ', '(', '{'])
        .next()
        .unwrap_or_default()
        .to_owned();
    Refusal::new(
        reason::UNSUPPORTED,
        format!("a service's host serves no {name}"),
    )
}

impl Hosted<'_> {
    fn granted(&self, capability: Capability) -> Result<(), Refusal> {
        match self.needs.contains(&capability) {
            true => Ok(()),
            false => Err(Refusal::new(
                reason::UNAUTHORIZED,
                format!("the endpoint needs no {}", capability.as_str()),
            )),
        }
    }

    async fn query(&self, program: &ProgramId, request: Vec<u8>) -> Result<Vec<u8>, Refusal> {
        self.client
            .ask(Layer::Confirmed, program, request)
            .await
            .map_err(|error| Refusal::new(reason::WRONG_STATE, error.to_string()))
    }

    async fn blob(&self, id: BlobId) -> Result<Option<Blob>, Refusal> {
        let unread = |error: String| Refusal::new(reason::WRONG_STATE, error);
        let framed = self
            .client
            .blobs(&[id])
            .await
            .map_err(|error| unread(error.to_string()))?;
        if framed.first().is_none_or(Option::is_none) {
            return Ok(None);
        }
        let kind = framed
            .first()
            .and_then(Option::as_ref)
            .and_then(|framed| blob::parse(framed))
            .map(|(header, _)| header.kind);
        let body = vouched::joined(&[id], framed).map_err(unread)?;
        Ok(kind.map(|kind| Blob { kind, body }))
    }

    fn finished(self, delivery: &Delivery) -> Called {
        let streamed = !matches!(delivery, Delivery::Whole) && self.evented;
        if !streamed {
            return Called::Whole(Answer::Output(self.output.unwrap_or_default()));
        }
        let Some(output) = self.output else {
            return Called::End(StreamEnd::Complete {
                status: 200,
                headers: Vec::new(),
            });
        };
        match abi::decode::<http::Response>(&output) {
            Ok(head) => Called::End(StreamEnd::Complete {
                status: head.status,
                headers: head.headers,
            }),
            Err(_) => Called::End(StreamEnd::Cut {
                reason: "output_unread".to_owned(),
            }),
        }
    }
}

#[async_trait::async_trait]
impl Host for Hosted<'_> {
    async fn call(&mut self, op: HostOp, _fuel: &mut Option<u64>) -> HostReply {
        match op {
            HostOp::Output(bytes) => {
                self.output = Some(bytes);
                HostReply::Done
            }
            HostOp::Event(data) if self.streams => match self.granted(Capability::Stream) {
                Ok(()) => {
                    self.evented = true;
                    let _ = self.answers.unbounded_send((self.id, Called::Event(data)));
                    HostReply::Done
                }
                Err(refusal) => HostReply::Refused(refusal),
            },
            HostOp::Query { program, request } => match self.granted(Capability::Chain) {
                Ok(()) => HostReply::Query(self.query(&program, request).await),
                Err(refusal) => HostReply::Refused(refusal),
            },
            HostOp::BlobGet(id) => match self.granted(Capability::Files) {
                Ok(()) => match self.blob(id).await {
                    Ok(blob) => HostReply::Blob(blob),
                    Err(refusal) => HostReply::Refused(refusal),
                },
                Err(refusal) => HostReply::Refused(refusal),
            },
            HostOp::Await {
                target,
                payload,
                acting,
            } => match needed(&target) {
                Some(capability) => match self.granted(capability) {
                    Ok(()) => {
                        let ticket = self.tickets;
                        self.tickets += 1;
                        self.awaited.push_back((ticket, target, payload));
                        HostReply::Ticket(ticket)
                    }
                    Err(refusal) => HostReply::Refused(refusal),
                },
                None => HostReply::Refused(unserved(&HostOp::Await {
                    target,
                    payload,
                    acting,
                })),
            },
            other => HostReply::Refused(unserved(&other)),
        }
    }
}

fn endpoint_of(stored: &[u8]) -> Result<Endpoint, String> {
    abi::decode(stored).map_err(|refusal| format!("the stored endpoint does not read: {refusal:?}"))
}

impl Runner {
    pub(crate) fn new(sources: Vec<Client>, light: Option<Arc<LightNode>>) -> Runner {
        Runner {
            sources,
            light,
            loaded: Mutex::new(None),
        }
    }

    fn source(&self) -> Result<&Client, String> {
        self.sources
            .first()
            .ok_or_else(|| "this halo node names no source".to_owned())
    }

    pub(crate) async fn endpoint(
        &self,
        role: &ProgramId,
        service: &str,
    ) -> Result<Option<Endpoint>, String> {
        if let Some(light) = &self.light {
            let row = Seek {
                key: keyed(b"endpoint/", service.as_bytes()),
                value: None,
            };
            let sought = light.seek(role, &[row], 0).await?;
            return match sought.first() {
                Some(Sought::Written(stored)) => endpoint_of(stored).map(Some),
                _ => Ok(None),
            };
        }
        let asked = abi::encode(&Query::Endpoint {
            service: service.to_owned(),
        });
        let answer = self
            .source()?
            .ask(Layer::Confirmed, role, asked)
            .await
            .map_err(|error| error.to_string())?;
        match abi::decode(&answer).map_err(|refusal| refusal.sentence)? {
            Reply::Endpoint(endpoint) => Ok(endpoint),
            _ => Err("egress answered an endpoint with something else".to_owned()),
        }
    }

    pub(crate) async fn capabilities(
        &self,
        role: &ProgramId,
        key: Vec<u8>,
    ) -> Result<Vec<Capability>, String> {
        if let Some(light) = &self.light {
            let row = Seek {
                key: keyed(b"capabilities/", &key),
                value: None,
            };
            let sought = light.seek(role, &[row], 0).await?;
            return match sought.first() {
                Some(Sought::Written(stored)) => abi::decode(stored).map_err(|refusal| {
                    format!("the stored capabilities do not read: {}", refusal.sentence)
                }),
                _ => Ok(Vec::new()),
            };
        }
        let asked = abi::encode(&Query::Capabilities { key });
        let answer = self
            .source()?
            .ask(Layer::Confirmed, role, asked)
            .await
            .map_err(|error| error.to_string())?;
        match abi::decode(&answer).map_err(|refusal| refusal.sentence)? {
            Reply::Capabilities(capabilities) => Ok(capabilities),
            _ => Err("egress answered capabilities with something else".to_owned()),
        }
    }

    fn loaded(&self, wasm: &Wasm, id: BlobId) -> (Runtime, Option<Code>) {
        let limits = (wasm.fuel, wasm.memory_bytes);
        let mut loaded = self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
        let stale = loaded.as_ref().is_some_and(|held| held.limits != limits);
        if stale {
            *loaded = None;
        }
        let held = loaded.get_or_insert_with(|| Loaded {
            limits,
            runtime: Runtime::new(Limits {
                fuel: wasm.fuel,
                memory_bytes: wasm.memory_bytes,
            }),
            codes: HashMap::new(),
        });
        (held.runtime.clone(), held.codes.get(&id).cloned())
    }

    async fn code(&self, wasm: &Wasm, id: BlobId) -> Result<(Runtime, Code), String> {
        let (runtime, held) = self.loaded(wasm, id);
        if let Some(code) = held {
            return Ok((runtime, code));
        }
        let framed = self
            .source()?
            .blobs(&[id])
            .await
            .map_err(|error| error.to_string())?;
        let module = vouched::joined(&[id], framed)?;
        let code = runtime.load(&module).map_err(|fault| fault.to_string())?;
        let limits = (wasm.fuel, wasm.memory_bytes);
        let mut loaded = self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(held) = loaded.as_mut().filter(|held| held.limits == limits) {
            held.codes.insert(id, code.clone());
        }
        Ok((runtime, code))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn run(
        &self,
        serving: &Serving,
        caller: &Caller<'_>,
        row: &RequestRow,
        body: Vec<u8>,
        endpoint: Endpoint,
        blocks: &mut (impl Blocks + Send),
        answers: &mpsc::UnboundedSender<(u64, Called)>,
    ) -> Called {
        let Some(wasm) = &serving.config.wasm else {
            return refused("this halo node runs no service wasm");
        };
        let unoffered: Vec<&str> = endpoint
            .needs
            .iter()
            .filter(|need| !wasm.offer.contains(need))
            .map(|need| need.as_str())
            .collect();
        if !unoffered.is_empty() {
            let reason = format!("this halo node offers no {}", unoffered.join(", "));
            return Called::Whole(Answer::Declined(reason));
        }
        let client = match self.source() {
            Ok(client) => client,
            Err(why) => return refused(why),
        };
        let roles = match client.status().await {
            Ok(status) => status.roles,
            Err(error) => return refused(error.to_string()),
        };
        let (runtime, code) = match self.code(wasm, endpoint.code).await {
            Ok(loaded) => loaded,
            Err(why) => return refused(why),
        };
        let service = row.request.service().to_owned();
        let env = Env {
            network: caller.chain.as_bytes().to_vec(),
            height: blocks.tip(),
            time: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_millis() as u64),
            me: service.clone(),
            origin: Origin::System,
            sender: None,
            roles,
            cause: Cause::Direct,
        };
        let mut hosted = Hosted {
            needs: &endpoint.needs,
            client,
            id: row.id,
            streams: !matches!(row.delivery, Delivery::Whole),
            answers,
            output: None,
            evented: false,
            awaited: VecDeque::new(),
            tickets: 0,
        };
        let once = match serving.local.settings(&service).await {
            Ok(settings) => settings.is_some(),
            Err(refusal) => return refused(refusal.sentence),
        };
        let taken = match once {
            true => serving.local.take(row.id).await,
            false => Ok(()),
        };
        if let Err(why) = taken {
            return Called::Whole(Answer::Declined(why));
        }
        let mut fuel = wasm.fuel;
        let asked = Invocation {
            env: env.clone(),
            call: ProgramCall::Execute(abi::encode(&(row, body))),
        };
        let mut ran = runtime.start(&code, asked, &mut hosted, &mut fuel).await;
        let mut streams = Streams::default();
        loop {
            let suspended = match ran {
                Ok(Ran::Done(Ok(()))) => return hosted.finished(&row.delivery),
                Ok(Ran::Done(Err(refusal))) => {
                    return Called::Whole(Answer::Declined(refusal.sentence));
                }
                Ok(Ran::Parked(suspended)) => suspended,
                Err(fault) => return refused(fault.to_string()),
            };
            let Some((ticket, target, payload)) = hosted.awaited.pop_front() else {
                return refused("the service parked with nothing awaited");
            };
            let answer = match target.as_str() {
                HTTP => fetched(serving, caller, &service, &payload, blocks).await,
                HTTP_OPEN => {
                    opened(serving, caller, &service, &payload, blocks, &mut streams).await
                }
                HTTP_NEXT => next_chunk(&payload, &mut streams).await,
                PROCESS => serving.local.process(&service, row.id, &payload).await,
                WORKDIR => serving.local.workdir(&service, row.id, &payload).await,
                _ => secret(serving, &service, &payload).await,
            };
            let resumed = Invocation {
                env: env.clone(),
                call: ProgramCall::Resume { ticket, answer },
            };
            ran = runtime
                .resume(suspended, resumed, &mut hosted, &mut fuel)
                .await;
        }
    }
}

fn reached(payload: &[u8], service: &str) -> Result<(String, http::Head, Vec<u8>), Refusal> {
    let (to, head, body): (String, http::Head, Vec<u8>) = abi::decode(payload)?;
    let reachable = to == service || to == HTTP;
    if !reachable {
        return Err(Refusal::new(
            reason::UNAUTHORIZED,
            format!("a service's http reaches its own upstream or {HTTP}, not {to}"),
        ));
    }
    Ok((to, head, body))
}

async fn opened(
    serving: &Serving,
    caller: &Caller<'_>,
    service: &str,
    payload: &[u8],
    blocks: &mut (impl Blocks + Send),
    streams: &mut Streams,
) -> Result<Vec<u8>, Refusal> {
    let (to, head, body) = reached(payload, service)?;
    let incoming = call::sent(serving, caller, &to, &head, body.into(), blocks)
        .await
        .map_err(|why| Refusal::new(reason::WRONG_STATE, why))?;
    let status = incoming.status().as_u16();
    let headers = call::end_to_end(call::received(&incoming));
    let stream = streams.opened;
    streams.opened += 1;
    streams.held.insert(stream, incoming);
    Ok(abi::encode(&http::Opened {
        status,
        headers,
        stream,
    }))
}

async fn next_chunk(payload: &[u8], streams: &mut Streams) -> Result<Vec<u8>, Refusal> {
    let stream: u64 = abi::decode(payload)?;
    let Some(incoming) = streams.held.get_mut(&stream) else {
        return Err(Refusal::new(
            reason::NOT_FOUND,
            format!("no stream {stream} is open: it ended, or was never opened"),
        ));
    };
    match incoming.chunk().await {
        Ok(Some(chunk)) => Ok(abi::encode(&Some(chunk.to_vec()))),
        Ok(None) => {
            streams.held.remove(&stream);
            Ok(abi::encode(&None::<Vec<u8>>))
        }
        Err(error) => {
            streams.held.remove(&stream);
            Err(Refusal::new(
                reason::WRONG_STATE,
                format!("stream {stream} broke off: {error}"),
            ))
        }
    }
}

async fn secret(serving: &Serving, service: &str, payload: &[u8]) -> Result<Vec<u8>, Refusal> {
    let ask: SecretAsk = abi::decode(payload)?;
    serving.local.secret(service, ask).await
}

async fn fetched(
    serving: &Serving,
    caller: &Caller<'_>,
    service: &str,
    payload: &[u8],
    blocks: &mut (impl Blocks + Send),
) -> Result<Vec<u8>, Refusal> {
    let (to, head, body) = reached(payload, service)?;
    let request = Request::Http {
        service: to,
        head,
        body: Vec::new(),
    };
    let called = call::answer(
        serving,
        caller,
        &request,
        &Delivery::Whole,
        body,
        blocks,
        |_| {},
    )
    .await;
    match called {
        Called::Whole(Answer::Output(response)) => Ok(response),
        Called::Whole(Answer::Failed(why)) => Err(Refusal::new(reason::WRONG_STATE, why)),
        Called::Whole(Answer::Declined(why)) => Err(Refusal::new(reason::UNSUPPORTED, why)),
        Called::Event(_) | Called::End(_) => Err(Refusal::new(
            reason::PROTOCOL,
            "a whole call answered a stream",
        )),
    }
}

#[cfg(test)]
mod tests;
