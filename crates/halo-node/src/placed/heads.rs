//! Which heads a placed program's code says its runs are handed: what its `ducktape.halo.heads`
//! section holds, read once at its load; code that says nothing this halo reads is handed each.
use abi::role::halo::{HEADS, Heads};
use wasmparser::{Parser, Payload};

#[cfg(test)]
mod tests;

pub(crate) fn declared(module: &[u8]) -> Heads {
    let sections = Parser::new(0).parse_all(module).filter_map(|payload| {
        let Ok(Payload::CustomSection(section)) = payload else {
            return None;
        };
        (section.name() == HEADS).then(|| section.data().to_vec())
    });
    let said = sections.last().and_then(|said| abi::decode(&said).ok());
    said.unwrap_or(Heads::Each)
}
