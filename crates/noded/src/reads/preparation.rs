use super::*;
use crate::offload;
use abi::HashKind;
use abi::role::reads::{Preparation, PreparationRow, Prepared, Product};

pub(super) fn ask<E: Context>(
    daemon: &Arc<Daemon<E>>,
    id: u64,
    bundle: Option<u64>,
    row: PreparationRow,
) -> JoinHandle<()> {
    let reader = daemon.clone();
    tokio::spawn(async move {
        let said = said(&reader, id, row.preparation).await;
        let _ = reader.reads.send(Heard::Answered { id, bundle, said });
    })
}

async fn said<E: Context>(daemon: &Daemon<E>, id: u64, request: Preparation) -> Option<Said> {
    let at = daemon.view().ok()?.tip().height;
    let prepared = match offload(move || prepare(request)).await {
        Ok(prepared) => prepared,
        Err(error) => Err(unrun(id, &error)),
    };
    let (outcome, reply) = match prepared {
        Ok((product, framed)) => (Ok(product), Some(framed)),
        Err(refusal) => (Err(refusal), None),
    };
    Some((Op::PreparedAnswer { id, at, outcome }, reply))
}

fn entry(
    hash: HashKind,
    kind: &str,
    body: &[u8],
    framed: &mut Vec<u8>,
) -> std::result::Result<Entry, Refusal> {
    let bytes = blob::frame(kind, body)?;
    let id = blob::id_of(hash, &bytes).map_err(Refusal::from)?;
    let entry = Entry {
        id,
        len: bytes.len() as u64,
        kind: kind.to_owned(),
    };
    framed.extend_from_slice(&bytes);
    Ok(entry)
}

fn prepare(request: Preparation) -> std::result::Result<(Product, Framed), Refusal> {
    let chunk_bytes = usize::try_from(request.chunk_bytes).map_err(|_| {
        Refusal::new(
            reason::INVALID_INPUT,
            "chunk size is not addressable on this worker",
        )
    })?;
    if chunk_bytes == 0 {
        return Err(Refusal::new(reason::INVALID_INPUT, "chunk size is zero"));
    }
    if !blob::is_kind(&request.kind) {
        return Err(Refusal::new(
            reason::INVALID_INPUT,
            "invalid preparation blob kind",
        ));
    }
    let mut framed = Vec::new();
    let chunks = request
        .body
        .chunks(chunk_bytes)
        .map(|body| entry(request.hash, &request.kind, body, &mut framed))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let prepared = Prepared {
        size: request.body.len() as u64,
        chunks: chunks.clone(),
    };
    let reply = entry(
        HashKind::Sha256,
        reads::KIND,
        &abi::encode(&prepared),
        &mut framed,
    )?;
    let entries = chunks
        .iter()
        .chain(std::iter::once(&reply))
        .map(|entry| blob::contract::Entry {
            id: entry.id,
            len: entry.len,
            kind: entry.kind.clone(),
        })
        .collect();
    Ok((
        Product {
            reply,
            produced: chunks,
        },
        Framed { entries, framed },
    ))
}

#[cfg(test)]
mod tests;
