//! The keeper ends a capture after the group stop. Drain the bytes then queued, even when
//! a writer outside the group still holds the output pipe. The end is told with a byte, not by
//! closing its pipe: a process another thread is starting holds a copy until it runs its program.
use std::fs::File;
use std::io::{self, PipeReader, PipeWriter, Read, Write as _};
use std::process::Command;
use std::time::SystemTime;

use rustix::event::{PollFd, PollFlags, poll};

use super::super::log;
use crate::placed::dialogue::Copying;

pub(super) struct Capture {
    input: Input,
    end: End,
    into: Into,
}

enum Into {
    Log(File),
    Dialogue(Copying),
}

struct End(PipeWriter);

struct Input {
    data: PipeReader,
    end: PipeReader,
    remaining: Option<u64>,
}

impl Capture {
    pub(super) fn attach(run: &mut Command, log: File) -> io::Result<Self> {
        let (data, writer) = io::pipe()?;
        let (input, end) = Input::new(data)?;
        run.stdout(writer.try_clone()?).stderr(writer);
        let into = Into::Log(log);
        Ok(Self { input, end, into })
    }

    pub(super) fn attach_dialogue(run: &mut Command, copying: Copying) -> io::Result<Self> {
        let (data, writer) = io::pipe()?;
        let (input, end) = Input::new(data)?;
        run.stdout(writer);
        let into = Into::Dialogue(copying);
        Ok(Self { input, end, into })
    }

    pub(super) fn start(self) -> impl FnOnce() {
        let Self { input, end, into } = self;
        let copying = std::thread::spawn(move || match into {
            Into::Log(log) => log::stamping(input, log, SystemTime::now),
            Into::Dialogue(copying) => copying.copied(input),
        });
        move || {
            let _ = end.tell();
            let _ = copying.join();
        }
    }
}

impl End {
    fn tell(mut self) -> io::Result<()> {
        self.0.write_all(&[0])
    }
}

impl Input {
    fn new(data: PipeReader) -> io::Result<(Self, End)> {
        let (end, signal) = io::pipe()?;
        let input = Self {
            data,
            end,
            remaining: None,
        };
        Ok((input, End(signal)))
    }
}

impl Read for Input {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let remaining = match self.remaining {
            Some(remaining) => remaining,
            None => {
                let mut fds = [
                    PollFd::new(&self.end, PollFlags::IN),
                    PollFd::new(&self.data, PollFlags::IN),
                ];
                rustix::io::retry_on_intr(|| poll(&mut fds, None))?;
                if fds[0].revents().is_empty() {
                    return self.data.read(buf);
                }
                rustix::io::ioctl_fionread(&self.data)?
            }
        };
        let mut queued = self.data.by_ref().take(remaining);
        let read = queued.read(buf)?;
        self.remaining = Some(queued.limit());
        Ok(read)
    }
}

#[cfg(test)]
mod tests;
