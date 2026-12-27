//! The sign that stands beside a program's files while a join makes them from nothing. The disk may
//! lose any of them until all are there, so whoever finds the sign takes nothing of them.
use commonware_runtime::Storage;

use super::{partition_prefix, removed, runtime};
use crate::Result;

const SIGN: &str = "unfinished";
const FILE: [u8; 1] = [0];

fn sign(name: &str) -> String {
    format!("{}{SIGN}", partition_prefix(name))
}

pub(crate) fn is_sign(partition: &str) -> bool {
    partition.ends_with(SIGN)
}

pub(crate) async fn begins(context: &impl Storage, name: &str) -> Result<()> {
    context.open(&sign(name), &FILE).await.map_err(runtime)?;
    Ok(())
}

pub(crate) async fn stands(context: &impl Storage, name: &str) -> Result<bool> {
    match context.scan(&sign(name)).await {
        Ok(_) => Ok(true),
        Err(commonware_runtime::Error::PartitionMissing(_)) => Ok(false),
        Err(error) => Err(runtime(error)),
    }
}

pub(crate) async fn ends(context: &impl Storage, name: &str) -> Result<()> {
    removed(context, &sign(name)).await
}
