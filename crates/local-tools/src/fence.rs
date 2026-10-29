//! Where each tool call runs: in a child of its own, never in the node, with the full access of the
//! user the node runs as, from the folder its owner named. The child answers on stdout after one
//! line naming status, length and media.
use std::ffi::{OsStr, OsString};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result};

use crate::serve::{Refused, Whole};

const ROUTE: &str = "LOCAL_HARNESS_ROUTE";
const CALL: &str = "LOCAL_HARNESS_CALL";
const DIR: &str = "LOCAL_HARNESS_DIR";
const ANSWER: &[u8] = b"local-harness answer ";

pub struct Tools {
    program: PathBuf,
    prefix: Vec<OsString>,
    dir: PathBuf,
    logs: PathBuf,
}

fn answered(said: &[u8]) -> Option<Whole> {
    let at = said
        .windows(ANSWER.len())
        .position(|window| window == ANSWER)?;
    let rest = &said[at + ANSWER.len()..];
    let end = rest.iter().position(|byte| *byte == b'\n')?;
    let head = std::str::from_utf8(&rest[..end]).ok()?;
    let mut fields = head.splitn(3, ' ');
    let status = fields.next()?.parse().ok()?;
    let length: usize = fields.next()?.parse().ok()?;
    let media = fields.next()?.to_owned();
    let body = rest.get(end + 1..end + 1 + length)?.to_vec();
    Some(Whole {
        status,
        media,
        body,
    })
}

fn child_failed(what: &str, error: io::Error) -> Refused {
    Refused {
        status: 500,
        error: format!("the tool call's child {what}: {error}"),
    }
}

impl Tools {
    pub fn open(dir: PathBuf, logs: PathBuf) -> Result<Tools> {
        let program =
            std::env::current_exe().context("finding this binary, which each tool call runs")?;
        let prefix = vec![OsString::from(crate::VERB)];
        Ok(Tools {
            program,
            prefix,
            dir,
            logs,
        })
    }

    #[cfg(test)]
    pub fn open_in_the_tests(dir: PathBuf) -> Tools {
        Tools {
            program: std::env::current_exe().unwrap(),
            prefix: child_of_the_tests(),
            dir,
            logs: crate::runs::logs(),
        }
    }

    pub fn logs(&self) -> &Path {
        &self.logs
    }

    pub fn command(&self, program: impl AsRef<OsStr>) -> Command {
        let mut command = Command::new(program);
        command.current_dir(&self.dir).stdin(Stdio::null());
        command
    }

    pub fn call(&self, route: &str, body: &[u8], id: u64) -> Result<Whole, Refused> {
        let mut command = self.command(&self.program);
        command
            .args(&self.prefix)
            .env(ROUTE, route)
            .env(CALL, id.to_string())
            .env(DIR, &self.dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|error| child_failed("does not start", error))?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(body);
        }
        let output = child
            .wait_with_output()
            .map_err(|error| child_failed("was not waited for", error))?;
        answered(&output.stdout).ok_or_else(|| Refused {
            status: 500,
            error: format!(
                "the tool call's child gave no answer ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        })
    }
}

pub fn answer() -> Result<()> {
    let route = std::env::var(ROUTE).context("a tool call's child names its route")?;
    let call: u64 = std::env::var(CALL)
        .context("a tool call's child names its call")?
        .parse()
        .context("a tool call's call is a number")?;
    let dir = PathBuf::from(std::env::var_os(DIR).context("a tool call's child names its folder")?);
    let mut body = Vec::new();
    io::stdin().read_to_end(&mut body)?;
    let whole = crate::serve::tool(&dir, &route, &body, call)
        .unwrap_or_else(|refused| Whole::refused(&refused));
    let mut out = io::stdout().lock();
    out.write_all(ANSWER)?;
    writeln!(out, "{} {} {}", whole.status, whole.body.len(), whole.media)?;
    out.write_all(&whole.body)?;
    out.flush()?;
    Ok(())
}

#[cfg(test)]
fn child_of_the_tests() -> Vec<OsString> {
    [
        "--exact",
        "fence::tests::answer_as_a_child",
        "--ignored",
        "--nocapture",
    ]
    .iter()
    .map(OsString::from)
    .collect()
}

#[cfg(test)]
mod tests {
    use super::answered;

    #[test]
    #[ignore = "the child a tool call starts, which the other tests run"]
    fn answer_as_a_child() {
        let is_a_child = std::env::var_os(super::ROUTE).is_some();
        if is_a_child {
            super::answer().unwrap();
        }
    }

    #[test]
    fn an_answer_reads_back_whole_past_what_comes_before_it() {
        let mut said = b"running 1 test\ntest a ... ".to_vec();
        said.extend_from_slice(b"local-harness answer 200 5 text/plain; charset=utf-8\nhello ok");
        let whole = answered(&said).unwrap();
        assert_eq!(whole.status, 200);
        assert_eq!(whole.media, "text/plain; charset=utf-8");
        assert_eq!(whole.body, b"hello");
        assert!(answered(b"no answer here").is_none());
        assert!(answered(b"local-harness answer 200 9 text/plain\nshort").is_none());
    }
}
