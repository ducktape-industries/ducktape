//! The keeper ends log capture after the group stop. Drain the bytes then queued, even when
//! a writer outside the group still holds the output pipe.
use std::fs::File;
use std::io::{self, PipeReader, PipeWriter, Read};
use std::process::Command;
use std::time::SystemTime;

use rustix::event::{PollFd, PollFlags, poll};

use super::super::log;

pub(super) struct Capture {
    input: Input,
    end: PipeWriter,
    log: File,
}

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
        Ok(Self { input, end, log })
    }

    pub(super) fn start(self) -> impl FnOnce() {
        let Self { input, end, log } = self;
        let stamping = std::thread::spawn(move || log::stamping(input, log, SystemTime::now));
        move || {
            drop(end);
            let _ = stamping.join();
        }
    }
}

impl Input {
    fn new(data: PipeReader) -> io::Result<(Self, PipeWriter)> {
        let (end, signal) = io::pipe()?;
        let input = Self {
            data,
            end,
            remaining: None,
        };
        Ok((input, signal))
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
