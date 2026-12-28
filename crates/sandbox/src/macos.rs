//! Confinement on macOS: `/usr/bin/sandbox-exec` runs the command under the Seatbelt profile
//! built from `Rules`, so the system's own tool applies it and nothing runs between fork and exec.
use std::ffi::OsStr;
use std::process::Command;

use crate::{Backend, Pids, Refused, Rules, seatbelt};

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

#[derive(Clone)]
pub struct Confined {
    profile: String,
}

pub fn backend() -> Result<Backend, Refused> {
    std::fs::metadata(SANDBOX_EXEC).map_err(Refused::NoSeatbelt)?;
    Ok(Backend::Seatbelt)
}

impl Rules {
    pub fn confined(&self, _: Pids) -> Result<Confined, Refused> {
        backend()?;
        let profile = seatbelt::profile(self)?;
        Ok(Confined { profile })
    }
}

impl Confined {
    pub fn command(self, program: impl AsRef<OsStr>) -> Command {
        let mut command = Command::new(SANDBOX_EXEC);
        command.arg("-p").arg(self.profile).arg("--").arg(program);
        command
    }
}

#[cfg(test)]
mod tests {
    use crate::Rules;

    #[test]
    fn a_confined_command_runs_through_sandbox_exec_under_its_rules_profile() {
        let profile = crate::seatbelt::profile(&Rules::default()).unwrap();
        let confined = super::Confined {
            profile: profile.clone(),
        };
        let command = confined.command("/bin/sh");
        assert_eq!(command.get_program(), super::SANDBOX_EXEC);
        let args: Vec<&str> = command
            .get_args()
            .map(|arg| arg.to_str().unwrap())
            .collect();
        assert_eq!(args, ["-p", profile.as_str(), "--", "/bin/sh"]);
    }
}
