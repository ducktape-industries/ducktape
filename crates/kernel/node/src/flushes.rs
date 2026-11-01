// Which ops a program's code says flush once predicted: the op tags its `ducktape.flushes` custom
// section lists, one byte each, read once per code the node runs.

use std::collections::{BTreeSet, HashMap};

use abi::BlobId;
use commonware_runtime::Spawner;
use commonware_storage::Context;
use host::{Flush, Source, Submission};
use wasmparser::{Parser, Payload};

const SECTION: &str = "ducktape.flushes";

#[derive(Default)]
pub(crate) struct Flushes {
    by_code: HashMap<BlobId, BTreeSet<u8>>,
}

impl Flushes {
    pub(crate) fn of<E>(&mut self, source: &Source<'_, E>, submission: &Submission) -> Flush
    where
        E: Context + Spawner,
    {
        let Some(code) = source.code(&submission.target) else {
            return Flush::Held;
        };
        let Some(tag) = submission.payload.first() else {
            return Flush::Held;
        };
        let Some(tags) = self.tags(source, code) else {
            return Flush::Held;
        };
        match tags.contains(tag) {
            true => Flush::Shown,
            false => Flush::Held,
        }
    }

    fn tags<E>(&mut self, source: &Source<'_, E>, code: BlobId) -> Option<&BTreeSet<u8>>
    where
        E: Context + Spawner,
    {
        let unread = !self.by_code.contains_key(&code);
        if unread {
            let module = source.code_module(&code).ok()??;
            self.by_code.insert(code, tags_in(&module));
        }
        self.by_code.get(&code)
    }
}

fn tags_in(module: &[u8]) -> BTreeSet<u8> {
    for payload in Parser::new(0).parse_all(module) {
        let Ok(payload) = payload else {
            return BTreeSet::new();
        };
        let Payload::CustomSection(custom) = payload else {
            continue;
        };
        let flushes = custom.name() == SECTION;
        if flushes {
            return custom.data().iter().copied().collect();
        }
    }
    BTreeSet::new()
}

#[cfg(test)]
mod tests {
    use wasm_encoder::{CustomSection, Module};

    use super::{SECTION, tags_in};

    fn module(sections: &[(&str, &[u8])]) -> Vec<u8> {
        let mut module = Module::new();
        for (name, data) in sections {
            module.section(&CustomSection {
                name: (*name).into(),
                data: (*data).into(),
            });
        }
        module.finish()
    }

    #[test]
    fn a_module_flushes_the_tags_its_section_lists_and_none_without_one() {
        let listed = module(&[("ducktape.schema", &[9]), (SECTION, &[0, 4, 7])]);
        assert_eq!(tags_in(&listed).into_iter().collect::<Vec<_>>(), [0, 4, 7]);
        assert!(tags_in(&module(&[("ducktape.schema", &[9])])).is_empty());
        assert!(tags_in(b"not a module").is_empty());
    }
}
