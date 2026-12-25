//! A program's interface as its code's `ducktape.schema` section carries it: the schema, the op,
//! query and reply it names and what each op returns, each value written from JSON and read back.
use std::fmt;

use abi::section::schema::{HTTP_RESPONSE, returned, roots};
use borsh::schema::{BorshSchemaContainer, Declaration};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::discover::Side;
use crate::{Fault, declared_at, decode, encode, fits, shape, spelled, variant, variant_named};

#[derive(Clone, Debug, PartialEq)]
pub struct Interface {
    pub schema: BorshSchemaContainer,
    pub op: Declaration,
    pub query: Declaration,
    pub reply: Declaration,
    pub returns: Option<Vec<(String, Declaration)>>,
}

// Why a section is no interface, worded to follow "the section".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unreadable {
    NotBorsh,
    Invalid,
    NoRoots,
    NoReturns,
}

impl fmt::Display for Unreadable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Unreadable::NotBorsh => "is no borsh schema",
            Unreadable::Invalid => "is no valid schema",
            Unreadable::NoRoots => "names no op, query and reply",
            Unreadable::NoReturns => "names what its ops return in no struct of them: declare a returns struct with one field per returning op",
        })
    }
}

impl Interface {
    pub fn read(section: &[u8]) -> Result<Interface, Unreadable> {
        let schema: BorshSchemaContainer =
            abi::decode(section).map_err(|_| Unreadable::NotBorsh)?;
        schema.validate().map_err(|_| Unreadable::Invalid)?;
        let named = roots(&schema).ok_or(Unreadable::NoRoots)?;
        let returns = match named.returns {
            Some(returns) => {
                let listed = returned(&schema, returns).ok_or(Unreadable::NoReturns)?;
                let owned = listed
                    .into_iter()
                    .map(|(op, of)| (op.to_owned(), of.to_owned()));
                Some(owned.collect())
            }
            None => None,
        };
        let (op, query, reply) = (
            named.op.to_owned(),
            named.query.to_owned(),
            named.reply.to_owned(),
        );
        Ok(Interface {
            schema,
            op,
            query,
            reply,
            returns,
        })
    }

    pub fn encode_op(&self, op: &Value) -> Result<Vec<u8>, Fault> {
        encode(&self.schema, &self.op, "op", op).map_err(|fault| self.sided(Side::Op, fault))
    }

    pub fn encode_query(&self, query: &Value) -> Result<Vec<u8>, Fault> {
        encode(&self.schema, &self.query, "query", query)
            .map_err(|fault| self.sided(Side::Query, fault))
    }

    // What `encode_op` would refuse in `op`, each value `hole` takes standing for any value.
    pub fn op_fits(&self, op: &Value, hole: fn(&Value) -> bool) -> Result<(), Fault> {
        fits(&self.schema, &self.op, "op", op, hole).map_err(|fault| self.sided(Side::Op, fault))
    }

    pub fn query_fits(&self, query: &Value, hole: fn(&Value) -> bool) -> Result<(), Fault> {
        fits(&self.schema, &self.query, "query", query, hole)
            .map_err(|fault| self.sided(Side::Query, fault))
    }

    fn sided(&self, side: Side, fault: Fault) -> Fault {
        let is = side.other();
        match fault {
            Fault::UnknownVariant { at, variant, .. }
                if at == side.word()
                    && variant_named(&self.schema, is.declaration(self), &variant).is_some() =>
            {
                Fault::OtherSide { at, variant, is }
            }
            fault => fault,
        }
    }

    pub fn decode_op(&self, op: &[u8]) -> Result<Value, Fault> {
        decode(&self.schema, &self.op, "op", op)
    }

    pub fn decode_reply(&self, reply: &[u8]) -> Result<Value, Fault> {
        decode(&self.schema, &self.reply, "reply", reply)
    }

    pub fn reply_at(&self, path: &str) -> Result<Declaration, Fault> {
        declared_at(&self.schema, &self.reply, "reply", path)
    }

    // The shapes of the op, the query, the reply and (where the schema names them) what each op
    // returns, with every type they reach.
    pub fn shape(&self) -> Result<Value, Fault> {
        let roots = [
            ("op", self.op.as_str()),
            ("query", self.query.as_str()),
            ("reply", self.reply.as_str()),
        ];
        let returns: Option<Vec<(&str, &str)>> = self.returns.as_ref().map(|returns| {
            let named = returns.iter().map(|(op, of)| (op.as_str(), of.as_str()));
            named.collect()
        });
        shape(&self.schema, &roots, returns.as_deref())
    }

    pub fn returned(&self, program: &str, payload: &[u8], output: &[u8]) -> Value {
        if output.is_empty() {
            return json!({ "ok": true });
        }
        let op = variant(&self.schema, &self.op, payload);
        let named = match &op {
            Some(op) => format!("its op {}", spelled(op)),
            None => "this op".to_owned(),
        };
        let declared = match (&self.returns, &op) {
            (Some(returns), Some(op)) => returns
                .iter()
                .find(|(returning, _)| returning == op)
                .map(|(_, of)| of.as_str()),
            _ => None,
        };
        let Some(of) = declared else {
            let why = match &self.returns {
                Some(_) => format!(
                    "the schema of program {program} names no type for what {named} returns"
                ),
                None => {
                    format!("the schema of program {program} names no type for what its ops return")
                }
            };
            return unread(output, &why);
        };
        if of == HTTP_RESPONSE {
            return http_response(output);
        }
        match decode(&self.schema, of, "returned", output) {
            Ok(value) => json!({ "ok": true, "returned": value }),
            Err(fault) => {
                let why = format!(
                    "the output does not read as {of}, the type the schema of program {program} names for {named}: {fault}"
                );
                unread(output, &why)
            }
        }
    }
}

pub fn unread(output: &[u8], why: &str) -> Value {
    let mut answer = unread_bytes(output, why);
    answer["ok"] = json!(true);
    answer
}

pub fn unread_bytes(bytes: &[u8], why: &str) -> Value {
    let sha256 = abi::hex(Sha256::digest(bytes).as_slice());
    json!({ "unread": why, "len": bytes.len(), "sha256": sha256 })
}

fn http_response(output: &[u8]) -> Value {
    let response = match abi::decode::<abi::role::halo::http::Response>(output) {
        Ok(response) => response,
        Err(fault) => {
            let why = format!("the answer is no HTTP response: {}", fault.sentence);
            return unread(output, &why);
        }
    };
    let (body_as, body) = body(response.body);
    json!({
        "ok": true,
        "status": response.status,
        "headers": response.headers,
        "body": body,
        "body_as": body_as,
    })
}

fn body(bytes: Vec<u8>) -> (&'static str, Value) {
    if let Ok(value) = serde_json::from_slice(&bytes) {
        return ("json", value);
    }
    match String::from_utf8(bytes) {
        Ok(text) => ("text", json!(text)),
        Err(fault) => ("hex", json!(abi::hex(fault.as_bytes()))),
    }
}
