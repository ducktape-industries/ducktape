//! A crosspond program for the node's tests: it opens links by handle, commits what it sends,
//! takes a header whose validators hold more than a third of the set it trusts, keyed by the
//! height its block settles, takes deliveries unproven at a height it took a header of, keeps each
//! header and packet it took, runs each op as the foreign account `foreign(link, account)` at its
//! port, writes each packet's settled row once its result is final, writes a low row when told,
//! keeps each low-water proof a delivery carried, and keeps each ack it is given and drops the
//! packet it acks.
use abi::carrier::crosspond::LinkId;
use abi::{AccountNumber, FOREIGN};
use borsh::{BorshDeserialize, BorshSerialize};

pub const SETTLE: u8 = 0xff;
pub const LOW: u8 = 0xfe;

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Settle {
    pub from: LinkId,
    pub seq: u64,
    pub output: Vec<u8>,
}

pub fn settle(settle: &Settle) -> Vec<u8> {
    [vec![SETTLE], abi::encode(settle)].concat()
}

pub fn low(to: LinkId, n: u64) -> Vec<u8> {
    [vec![LOW], abi::encode(&(to, n))].concat()
}

pub fn foreign(link: LinkId, account: AccountNumber) -> AccountNumber {
    FOREIGN | (link << 32) | (account & u64::from(u32::MAX))
}

pub fn link_key(link: LinkId) -> Vec<u8> {
    [b"link/".as_slice(), &link.to_be_bytes()].concat()
}

pub fn trusted_key(link: LinkId) -> Vec<u8> {
    [b"trusted/".as_slice(), &link.to_be_bytes()].concat()
}

pub fn header_key(link: LinkId, epoch: u64) -> Vec<u8> {
    [
        b"header/".as_slice(),
        &link.to_be_bytes(),
        &epoch.to_be_bytes(),
    ]
    .concat()
}

pub fn proven_key(link: LinkId, seq: u64) -> Vec<u8> {
    [
        b"proven/".as_slice(),
        &link.to_be_bytes(),
        &seq.to_be_bytes(),
    ]
    .concat()
}

pub fn acked_key(link: LinkId, seq: u64) -> Vec<u8> {
    [
        b"acked/".as_slice(),
        &link.to_be_bytes(),
        &seq.to_be_bytes(),
    ]
    .concat()
}

pub fn lowered_key(link: LinkId, n: u64) -> Vec<u8> {
    [
        b"lowered/".as_slice(),
        &link.to_be_bytes(),
        &n.to_be_bytes(),
    ]
    .concat()
}

pub fn receipts_of(link: LinkId) -> Vec<u8> {
    [b"receipt/".as_slice(), &link.to_be_bytes()].concat()
}

pub fn receipt_key(link: LinkId, seq: u64) -> Vec<u8> {
    [receipts_of(link), seq.to_be_bytes().to_vec()].concat()
}

pub fn certified_epoch(certificate: &[u8]) -> Option<u64> {
    varint(certificate)
}

pub fn proven_height(block: &[u8]) -> Option<u64> {
    varint(block)?.checked_sub(1)
}

fn varint(bytes: &[u8]) -> Option<u64> {
    let mut value = 0u64;
    for (index, byte) in bytes.iter().enumerate().take(10) {
        let bits = u64::from(byte & 0x7f);
        value |= bits.checked_shl(7 * index as u32)?;
        let last = byte & 0x80 == 0;
        if last {
            return Some(value);
        }
    }
    None
}

#[cfg(target_arch = "wasm32")]
mod program {
    use abi::kernel::access::{Need, Resource};
    use abi::{Cause, Env, Message, Outcome, Refusal, Scan, reason};
    use crosspond_contract::{
        Acked, Header, Link, LinkId, Op, Packet, Proven, Query as Ask, Receipt, Reply, Settled,
        commitment_key, low_key, settled_key,
    };
    use program::{Execute, Program, Query, Reads};

    use crate::{
        LOW, SETTLE, Settle, acked_key, certified_epoch, foreign, header_key, link_key,
        lowered_key, proven_height, proven_key, receipt_key, receipts_of, trusted_key,
    };

    const NEXT_LINK: &[u8] = b"next-link";

    type Result<T> = core::result::Result<T, Refusal>;
    type Kept = Option<core::result::Result<Vec<u8>, Refusal>>;

    struct Crosspond;

    fn seq_of(prefix: &[u8], key: &[u8]) -> Option<u64> {
        let seq = key.strip_prefix(prefix)?;
        Some(u64::from_be_bytes(seq.try_into().ok()?))
    }

    fn item_key(source: &str, item: u64) -> Vec<u8> {
        [b"item/", source.as_bytes(), b"/", &item.to_be_bytes()].concat()
    }

    fn link(ctx: &impl Reads, link: LinkId) -> Result<Link> {
        ctx.record(link_key(link))?
            .ok_or_else(|| Refusal::new(reason::NOT_FOUND, format!("no link {link}")))
    }

    fn send(ctx: &mut Execute, env: &Env, to: LinkId, port: String, op: Vec<u8>) -> Result<()> {
        let mut row = link(ctx, to)?;
        let packet = Packet {
            source: to,
            destination: row.peer.unwrap_or_default(),
            seq: row.next_out,
            from: 0,
            name: String::new(),
            via: None,
            port,
            op,
            sent: env.time,
            deadline: None,
        };
        ctx.put(commitment_key(to, packet.seq), &packet);
        row.next_out += 1;
        ctx.put(link_key(to), &row);
        ctx.output(abi::encode(&packet.seq));
        Ok(())
    }

    fn header(ctx: &mut Execute, from: LinkId, header: Header) -> Result<()> {
        let mut row = link(ctx, from)?;
        let epoch = certified_epoch(&header.certificate)
            .ok_or_else(|| Refusal::new(reason::INVALID_INPUT, "the certificate names no epoch"))?;
        let height = proven_height(&header.block)
            .ok_or_else(|| Refusal::new(reason::INVALID_INPUT, "the block names no height"))?;
        let trusted: Vec<Vec<u8>> = ctx.record(trusted_key(from))?.unwrap_or_default();
        let overlap = header
            .validators
            .iter()
            .filter(|key| trusted.contains(key))
            .count();
        if overlap * 3 <= trusted.len() {
            return Err(Refusal::new(
                reason::NOT_YET,
                format!(
                    "{overlap} of the {} validators trusted at epoch {} seat epoch {epoch}",
                    trusted.len(),
                    row.trusted
                ),
            ));
        }
        ctx.put(header_key(from, height), &header);
        if row.header.is_none_or(|held| height > held) {
            ctx.put(trusted_key(from), &header.validators);
            row.validators = header.validators;
            row.trusted = epoch;
            row.header = Some(height);
        }
        ctx.put(link_key(from), &row);
        Ok(())
    }

    fn deliver(
        ctx: &mut Execute,
        from: LinkId,
        height: u64,
        acked: u64,
        packets: Vec<Proven>,
    ) -> Result<()> {
        let mut row = link(ctx, from)?;
        let taken: Option<Header> = ctx.record(header_key(from, height))?;
        if taken.is_none() {
            return Err(Refusal::new(
                reason::STALE,
                format!("the link took no header proving height {height}"),
            ));
        }
        let prefix = receipts_of(from);
        let kept: Vec<(Vec<u8>, Kept)> = ctx.records(Scan::prefix(prefix.clone()))?;
        for (key, _) in kept {
            let Some(seq) = seq_of(&prefix, &key).filter(|seq| *seq < acked) else {
                continue;
            };
            ctx.delete(key);
            ctx.delete(settled_key(from, seq));
        }
        for proven in packets {
            let seq = proven.packet.seq;
            if seq < row.next_in {
                continue;
            }
            if seq > row.next_in {
                return Err(Refusal::new(
                    reason::NOT_YET,
                    format!("packet {seq} is ahead of packet {}", row.next_in),
                ));
            }
            row.next_in += 1;
            ctx.put(proven_key(from, seq), &proven);
            ctx.put(receipt_key(from, seq), &Kept::None);
            let Packet {
                from: account,
                port,
                op,
                ..
            } = proven.packet;
            let later = port == "later";
            if later {
                continue;
            }
            let message = Message {
                target: port,
                payload: op,
                reply: true,
                acting: Some(foreign(from, account)),
            };
            let item = ctx.send(message);
            ctx.put(item_key(&item.source, item.item), &(from, seq));
        }
        ctx.put(link_key(from), &row);
        Ok(())
    }

    fn completed(ctx: &mut Execute, source: &str, item: u64, outcome: &Outcome) -> Result<()> {
        let Some((from, seq)) = ctx.record::<(LinkId, u64)>(item_key(source, item))? else {
            return Ok(());
        };
        let result = match outcome {
            Outcome::Applied { output } => Ok(output.clone()),
            Outcome::Rejected(refusal) => Err(refusal.clone()),
        };
        settled(ctx, from, seq, result)
    }

    fn settled(
        ctx: &mut Execute,
        from: LinkId,
        seq: u64,
        result: core::result::Result<Vec<u8>, Refusal>,
    ) -> Result<()> {
        let proven: Proven = ctx.record(proven_key(from, seq))?.ok_or_else(|| {
            Refusal::new(
                reason::NOT_FOUND,
                format!("this fixture took no packet {seq}"),
            )
        })?;
        let row = Settled {
            source: proven.packet.source,
            destination: from,
            seq,
            packet: ctx.sha256(abi::encode(&proven.packet)),
            result: result.clone(),
        };
        ctx.put(receipt_key(from, seq), &Some(result));
        ctx.put(settled_key(from, seq), &row);
        Ok(())
    }

    impl Program for Crosspond {
        fn init(_ctx: &mut Execute, _env: &Env, _params: &[u8]) -> Result<()> {
            Ok(())
        }

        fn execute(ctx: &mut Execute, env: &Env, payload: &[u8]) -> Result<()> {
            match &env.cause {
                Cause::Completion { item, outcome } => {
                    return completed(ctx, &item.source, item.item, outcome);
                }
                Cause::Message(_) => {
                    ctx.output(payload.to_vec());
                    return Ok(());
                }
                _ => {}
            }
            if let Some((&SETTLE, rest)) = payload.split_first() {
                let Settle { from, seq, output } = abi::decode(rest)?;
                return settled(ctx, from, seq, Ok(output));
            }
            if let Some((&LOW, rest)) = payload.split_first() {
                let (to, n): (LinkId, u64) = abi::decode(rest)?;
                ctx.put(low_key(to, n), &());
                return Ok(());
            }
            match abi::decode(payload)? {
                Op::Open {
                    network,
                    name,
                    epoch_length,
                    epoch,
                    validators,
                    peer,
                    ..
                } => {
                    let id: LinkId = ctx.record(NEXT_LINK)?.unwrap_or(1);
                    ctx.put(NEXT_LINK, &(id + 1));
                    ctx.put(trusted_key(id), &validators);
                    let row = Link {
                        network,
                        peer,
                        name,
                        epoch_length,
                        trusted: epoch,
                        header: None,
                        next_in: 1,
                        next_out: 1,
                        refused: None,
                        closed: false,
                        validators,
                    };
                    ctx.put(link_key(id), &row);
                    ctx.output(abi::encode(&id));
                    Ok(())
                }
                Op::Send { to, port, op, .. } => send(ctx, env, to, port, op),
                Op::Header {
                    link,
                    header: given,
                } => header(ctx, link, given),
                Op::DeliverProven {
                    link,
                    height,
                    header: carried,
                    low,
                    packets,
                } => {
                    if let Some(carried) = carried {
                        header(ctx, link, carried)?;
                    }
                    let acked = low.as_ref().map_or(0, |low| low.n);
                    if let Some(low) = low {
                        ctx.put(lowered_key(link, low.n), &(height, low));
                    }
                    deliver(ctx, link, height, acked, packets)
                }
                Op::Acked {
                    link,
                    acked:
                        Acked {
                            height,
                            header,
                            acks,
                        },
                } => {
                    if let Some(header) = header {
                        ctx.put(header_key(link, height), &header);
                    }
                    for ack in acks {
                        let seq = ack.settled.seq;
                        ctx.delete(commitment_key(link, seq));
                        ctx.put(acked_key(link, seq), &(height, ack));
                    }
                    Ok(())
                }
                _ => Err(Refusal::new(
                    reason::UNSUPPORTED,
                    "this fixture opens, sends, takes headers, delivers and takes acks",
                )),
            }
        }

        fn access(_ctx: &mut Query, _env: &Env, _payload: &[u8]) -> Result<Vec<Need>> {
            Ok(Vec::new())
        }

        fn resource(_ctx: &mut Query, _env: &Env, _key: &str) -> Result<Resource> {
            Ok(Resource::default())
        }

        fn read(ctx: &mut Query, _env: &Env, read: abi::carrier::Read) -> Result<()> {
            let abi::carrier::Read::Crosspond(abi::carrier::crosspond::Read::Link { link }) = read
            else {
                return Err(Refusal::new(
                    reason::UNSUPPORTED,
                    "this fixture answers links",
                ));
            };
            let answer = abi::carrier::crosspond::Answer::Link(ctx.record(link_key(link))?);
            ctx.reply(&abi::carrier::Answer::Crosspond(answer));
            Ok(())
        }

        fn query(ctx: &mut Query, _env: &Env, request: &[u8]) -> Result<()> {
            let reply = match abi::decode(request)? {
                Ask::Link { link } => Reply::Link(ctx.record(link_key(link))?),
                Ask::Outbound { to, after, limit } => {
                    let mut prefix = commitment_key(to, 0);
                    prefix.truncate(prefix.len() - size_of::<u64>());
                    let out: Vec<(Vec<u8>, Packet)> = ctx.records(Scan::prefix(prefix))?;
                    let mut packets: Vec<Packet> = out
                        .into_iter()
                        .map(|(_, packet)| packet)
                        .filter(|packet| packet.seq > after)
                        .collect();
                    let more = limit.is_some_and(|limit| packets.len() > limit as usize);
                    if let Some(limit) = limit {
                        packets.truncate(limit as usize);
                    }
                    let next = more
                        .then(|| packets.last().map(|packet| packet.seq))
                        .flatten();
                    Reply::Outbound { packets, next }
                }
                Ask::Receipts { from, after } => {
                    let prefix = receipts_of(from);
                    let kept: Vec<(Vec<u8>, Kept)> = ctx.records(Scan::prefix(prefix.clone()))?;
                    let receipts = kept
                        .into_iter()
                        .filter_map(|(key, result)| {
                            let seq = seq_of(&prefix, &key)?;
                            Some(Receipt { seq, result })
                        })
                        .filter(|receipt| receipt.seq > after)
                        .collect();
                    Reply::Receipts(receipts)
                }
                _ => {
                    return Err(Refusal::new(
                        reason::UNSUPPORTED,
                        "this fixture answers links, outbound packets and receipts",
                    ));
                }
            };
            ctx.reply(&reply);
            Ok(())
        }
    }

    program::program!(Crosspond);
}
