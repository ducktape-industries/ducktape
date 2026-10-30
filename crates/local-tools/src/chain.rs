//! The check every call passes before anything runs: egress's own row for the request, read from
//! the node that serves it, is open, came from harness, matches what arrived byte for byte, and was
//! sent by an active agent the operator named for this computer and still manages.
use std::collections::BTreeSet;

use abi::BlobId;
use abi::role::egress::{Request as Asked, RequestRow};
use abi::role::identity::{Category, Kind, Standing};

use crate::http::Request;
use crate::serve::Refused;

pub const PROGRAM: &str = "harness";
pub const EVERY: &str = "every";

pub trait Chain: Send + Sync {
    fn row(&self, id: u64) -> Result<Option<RequestRow>, String>;
    fn sender(&self, id: u64) -> Result<Option<u64>, String>;
    fn kind(&self, account: u64) -> Result<Option<Kind>, String>;
    fn body(&self, parts: &[BlobId]) -> Result<Option<Vec<u8>>, String>;
    fn open_on(&self, node: &[u8]) -> Result<BTreeSet<u64>, String>;
}

pub struct Expect {
    pub chain: String,
    pub service: String,
    pub manager: u64,
    pub agents: BTreeSet<u64>,
}

pub struct Checked {
    pub id: u64,
    pub every: Option<u64>,
    pub node: Vec<u8>,
}

pub struct Node {
    chain: Box<dyn Chain>,
    expect: Expect,
}

fn forbidden(error: String) -> Refused {
    Refused { status: 403, error }
}

fn unavailable(error: String) -> Refused {
    Refused { status: 503, error }
}

impl Node {
    pub fn new(chain: Box<dyn Chain>, expect: Expect) -> Node {
        Node { chain, expect }
    }

    fn row(&self, id: u64) -> Result<RequestRow, Refused> {
        let chain = &self.expect.chain;
        match self.chain.row(id) {
            Ok(Some(row)) => Ok(row),
            Ok(None) => Err(forbidden(format!("request {id} is not open on {chain}"))),
            Err(error) => Err(unavailable(format!(
                "request {id} could not be read from {chain}: {error}"
            ))),
        }
    }

    fn admitted(&self, id: u64) -> Result<(), Refused> {
        let manager = self.expect.manager;
        let sender = match self.chain.sender(id) {
            Ok(Some(sender)) => sender,
            Ok(None) => {
                return Err(unavailable(format!(
                    "egress names no sender for request {id}, so this computer can't tell who sent it"
                )));
            }
            Err(error) => {
                return Err(unavailable(format!(
                    "request {id}'s sender could not be read: {error}"
                )));
            }
        };
        let named = self.expect.agents.contains(&sender);
        let kind = match named {
            true => self.chain.kind(sender).map_err(|error| {
                unavailable(format!("account {sender} could not be read: {error}"))
            })?,
            false => None,
        };
        match kind {
            Some(Kind::Program {
                manager: managed_by,
                category: Category::Agent,
                standing: Standing::Active,
                ..
            }) if managed_by == manager => Ok(()),
            _ => {
                let agents: Vec<String> = self.expect.agents.iter().map(u64::to_string).collect();
                let agents = match agents.is_empty() {
                    true => "none".to_owned(),
                    false => agents.join(", "),
                };
                Err(forbidden(format!(
                    "request {id} was sent by account {sender}; this computer works for the active agents account {manager} manages and named: {agents}"
                )))
            }
        }
    }

    pub fn still_open(&self, id: u64) -> Result<(), Refused> {
        self.row(id).map(|_| ())
    }

    pub fn open_on(&self, node: &[u8]) -> Result<BTreeSet<u64>, Refused> {
        self.chain.open_on(node).map_err(|error| {
            unavailable(format!(
                "the node's open requests could not be read from {}: {error}",
                self.expect.chain
            ))
        })
    }

    pub fn check(&self, request: &Request) -> Result<Checked, Refused> {
        let expect = &self.expect;
        let chain = request.header("ducktape-chain").unwrap_or_default();
        if chain != expect.chain {
            return Err(forbidden(format!(
                "this computer answers {}; the call names chain {chain:?}",
                expect.chain
            )));
        }
        let program = request.header("ducktape-program").unwrap_or_default();
        if program != PROGRAM {
            return Err(forbidden(format!(
                "this computer answers calls from {PROGRAM}; the call names program {program:?}"
            )));
        }
        let named = request.header("ducktape-request").unwrap_or_default();
        let Ok(id) = named.parse::<u64>() else {
            return Err(Refused {
                status: 400,
                error: format!("ducktape-request is {named:?}, not a request number"),
            });
        };
        let row = self.row(id)?;
        let Asked::Http {
            service,
            head,
            body,
        } = &row.request
        else {
            return Err(forbidden(format!("request {id} is not an http call")));
        };
        let differs = |what: &str| forbidden(format!("the call's {what} is not request {id}'s"));
        if *service != expect.service {
            return Err(forbidden(format!(
                "request {id} is for service {service}; this computer is {}",
                expect.service
            )));
        }
        if row.requester != PROGRAM {
            return Err(forbidden(format!(
                "request {id} was made by program {}, not {PROGRAM}",
                row.requester
            )));
        }
        if head.method.as_str() != request.method {
            return Err(differs("method"));
        }
        if head.target != request.target {
            return Err(differs("target"));
        }
        for (name, value) in &head.headers {
            if request.header(name) != Some(value.as_str()) {
                return Err(differs(&format!("header {name}")));
            }
        }
        let asked = head
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(EVERY));
        if asked.is_none() && request.header(EVERY).is_some() {
            return Err(differs(&format!("header {EVERY}")));
        }
        let every = match asked {
            Some((_, value)) => match value.parse::<u64>() {
                Ok(every) if every > 0 => Some(every),
                _ => {
                    return Err(Refused {
                        status: 400,
                        error: format!(
                            "{EVERY} is {value:?}, not a whole number of seconds from 1"
                        ),
                    });
                }
            },
            None => None,
        };
        self.admitted(id)?;
        match self.chain.body(body) {
            Ok(Some(held)) if held == request.body => Ok(Checked {
                id,
                every,
                node: row.node.clone(),
            }),
            Ok(_) => Err(differs("body")),
            Err(error) => Err(unavailable(format!(
                "request {id}'s body could not be read from {}: {error}",
                expect.chain
            ))),
        }
    }
}
