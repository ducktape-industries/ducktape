//! The preparation process: compiles one code on every engine a node may run it on, on one thread
//! and within a bound on the bytes it holds, and ends when the node that asked does. A code whose
//! runs need a deeper stack than each has is kept, for a block that must run it, but not prepared.
use std::io::{self, Read};
use std::path::Path;

use borsh::{BorshDeserialize, BorshSerialize};

use crate::{Prepared, Recipe, Runtime, compile, heap};

const LAST: i32 = 19;

pub const TOO_DEEP: i32 = 4;

/// One code to prepare, as the node writes it to the process's stdin and leaves it open.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Job {
    pub code: String,
    pub engines: Vec<Recipe>,
    pub memory_bytes: u64,
    pub wasm: Vec<u8>,
}

impl Job {
    pub fn read(asked: &mut impl Read) -> io::Result<Job> {
        Job::deserialize_reader(asked)
    }

    pub fn is_kept(&self, images: &Path) -> bool {
        let mut prepared = self.prepared(images);
        prepared.all(|prepared| prepared == Some(Prepared::Fits))
    }

    fn is_too_deep(&self, images: &Path) -> bool {
        let mut prepared = self.prepared(images);
        prepared.any(|prepared| prepared == Some(Prepared::TooDeep))
    }

    fn prepared(&self, images: &Path) -> impl Iterator<Item = Option<Prepared>> {
        let engines = self.engines.iter();
        engines.map(|recipe| Runtime::of(*recipe).prepared(images, &self.code))
    }

    pub fn run(&self, images: &Path) -> io::Result<()> {
        compile::on_one_thread(|| {
            self.engines.iter().try_for_each(|recipe| {
                Runtime::of(*recipe).keep_image(&self.wasm, images, &self.code)
            })
        })?
    }
}

/// Serves the job `asked` carries and keeps what each engine made of it under `images`, behind
/// everything else the machine runs: the last to get a core and the first to go for memory.
pub fn serve(mut asked: impl Read + Send + 'static, images: &Path) -> io::Result<()> {
    let _ = rustix::process::nice(LAST);
    #[cfg(target_os = "linux")]
    let _ = std::fs::write("/proc/self/oom_score_adj", "1000");
    let job = Job::read(&mut asked)?;
    std::thread::spawn(move || {
        let _ = asked.read(&mut [0]);
        std::process::exit(1);
    });
    heap::bound(job.memory_bytes);
    job.run(images)?;
    if job.is_too_deep(images) {
        std::process::exit(TOO_DEEP);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Limits;

    #[test]
    fn a_code_that_needs_a_deeper_stack_than_each_run_has_is_kept_and_not_prepared() {
        let images = tempfile::tempdir().unwrap();
        let runtimes = [Runtime::counted(Limits::default()), Runtime::bounded(1, 1)];
        let job = Job {
            code: "aa".to_owned(),
            engines: runtimes.iter().map(Runtime::recipe).collect(),
            memory_bytes: u64::MAX,
            wasm: wat::parse_str("(module (func))").unwrap(),
        };
        assert!(!job.is_kept(images.path()) && !job.is_too_deep(images.path()));
        job.run(images.path()).unwrap();
        assert!(job.is_kept(images.path()) && !job.is_too_deep(images.path()));

        let [_, bounded] = &runtimes;
        let rewritten = crate::kept::digest(&bounded.source(&job.wasm).unwrap().wasm);
        let has = bounded.engine.get_max_wasm_stack();
        let place = bounded.place(images.path(), &job.code);
        place.note(&rewritten, has).unwrap();
        assert!(job.is_kept(images.path()) && !job.is_too_deep(images.path()));
        place.note(&rewritten, has + 1).unwrap();
        assert!(!job.is_kept(images.path()) && job.is_too_deep(images.path()));
        assert!(
            bounded
                .kept(crate::Side::Chain, images.path(), &job.code)
                .is_some()
        );
    }
}
