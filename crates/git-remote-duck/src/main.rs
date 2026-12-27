// The git-remote-duck binary on its own, for a computer that only uses git: called by that name it is git's remote
// helper, and by any other it is `git duck`. The `ducktape` and `halo` binaries hold the same helper.

use std::process::ExitCode;

fn main() -> ExitCode {
    git_remote_duck::helped().unwrap_or_else(git_remote_duck::duck::main)
}
