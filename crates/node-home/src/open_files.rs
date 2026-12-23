//! How many files and sockets a process may have open: a node and a halo take the most their system
//! gives them, since each link, session and lane run holds one.

use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

const DARWIN_OPEN_MAX: u64 = 10240;

pub fn raise_open_file_limit() {
    let held = getrlimit(Resource::Nofile);
    let Some(current) = held.current else {
        return;
    };
    for ceiling in [held.maximum, Some(DARWIN_OPEN_MAX)].into_iter().flatten() {
        if current >= ceiling {
            return;
        }
        let raised = Rlimit {
            current: Some(ceiling),
            maximum: held.maximum,
        };
        if setrlimit(Resource::Nofile, raised).is_ok() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_may_open_as_many_files_as_its_system_gives_it() {
        raise_open_file_limit();
        let held = getrlimit(Resource::Nofile);
        let most = |current| Some(current) == held.maximum || current >= DARWIN_OPEN_MAX;
        assert!(held.current.is_none_or(most), "{held:?}");
    }
}
