//! The preparation process: compiles one code on every engine a node may run it on, on one thread
//! and within a bound on the bytes it holds, so a compile that never ends takes nothing of the
//! node that asked but the process it started, which ends when the node does.
use std::io::{self, Read};
use std::path::Path;

use borsh::{BorshDeserialize, BorshSerialize};

use crate::{Recipe, Runtime, compile, heap};

const LAST: i32 = 19;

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

    /// Whether each engine kept what it made of the code, whichever process had it do so.
    pub fn is_kept(&self, images: &Path) -> bool {
        let mut engines = self.engines.iter();
        engines.all(|recipe| Runtime::of(*recipe).holds_image(&self.wasm, images, &self.code))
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
    job.run(images)
}
