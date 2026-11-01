//! What the supervisor hears and does: its signals, the node.toml watch, its timers, and the
//! processes it spawns and signals.

use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::time::{Duration, Instant};

use crate::supervisor::{Directive, Event, Service, Timer};
use crate::system::{self, Signal};
use crate::{desktop, devices, node};

const EARLIEST_TIMER: Duration = Duration::from_nanos(1);

pub struct World {
    signals: OwnedFd,
    config: OwnedFd,
    clock: OwnedFd,
    timers: Vec<(Instant, Timer)>,
}

impl World {
    pub fn open() -> io::Result<Self> {
        // SAFETY: timerfd_create only returns a new descriptor or -1.
        let clock = system::owned(unsafe {
            libc::timerfd_create(
                libc::CLOCK_MONOTONIC,
                libc::TFD_CLOEXEC | libc::TFD_NONBLOCK,
            )
        })?;
        Ok(Self {
            signals: system::supervised_signals()?,
            config: node::watch_config()?,
            clock,
            timers: Vec::new(),
        })
    }

    pub fn perform(&mut self, directive: Directive) -> io::Result<Option<Event>> {
        match directive {
            Directive::Say(line) => {
                crate::say(&line);
                Ok(None)
            }
            Directive::Spawn(service) => Ok(Some(spawn(service))),
            Directive::After { delay, timer } => {
                self.timers.push((Instant::now() + delay, timer));
                self.arm()?;
                Ok(None)
            }
            Directive::Stop { pid } => {
                system::signal(pid, libc::SIGTERM);
                Ok(None)
            }
            Directive::Kill { pid } => {
                system::signal(pid, libc::SIGKILL);
                Ok(None)
            }
            Directive::EndRemaining => {
                system::signal(system::EVERY_PROCESS, libc::SIGTERM);
                Ok(no_processes_left())
            }
            Directive::KillRemaining => {
                system::signal(system::EVERY_PROCESS, libc::SIGKILL);
                Ok(None)
            }
            Directive::PowerOff => system::power_off(),
        }
    }

    pub fn next_events(&mut self) -> io::Result<Vec<Event>> {
        let mut ready = [
            readable(&self.signals),
            readable(&self.config),
            readable(&self.clock),
        ];
        // SAFETY: ready holds ready.len() pollfd entries for the call.
        let polled = unsafe { libc::poll(ready.as_mut_ptr(), ready.len() as libc::nfds_t, -1) };
        let failed = polled < 0;
        if failed {
            return interrupted_or(io::Error::last_os_error());
        }
        let [signals, config, clock] = ready.map(|polled| polled.revents & libc::POLLIN != 0);
        let mut events = Vec::new();
        if signals {
            events.extend(self.signal_events()?);
        }
        if config {
            let written = node::config_written(&self.config)?;
            if written {
                events.push(Event::NodeConfigured);
            }
        }
        if clock {
            events.extend(self.due_timers()?);
        }
        Ok(events)
    }

    fn signal_events(&self) -> io::Result<Vec<Event>> {
        match system::read_signal(&self.signals)? {
            Signal::ChildExited => {
                let at = Instant::now();
                let mut events: Vec<Event> = system::reap()
                    .into_iter()
                    .map(|(pid, exit)| Event::ProcessExited { pid, exit, at })
                    .collect();
                events.extend(no_processes_left());
                Ok(events)
            }
            Signal::StopAsked => Ok(vec![Event::StopRequested]),
        }
    }

    fn due_timers(&mut self) -> io::Result<Vec<Event>> {
        let mut expirations = [0u8; 8];
        // SAFETY: expirations is writable for its whole length, and the descriptor never blocks.
        let _ = unsafe {
            libc::read(
                self.clock.as_raw_fd(),
                expirations.as_mut_ptr().cast(),
                expirations.len(),
            )
        };
        let now = Instant::now();
        let (due, later): (Vec<_>, Vec<_>) = self
            .timers
            .drain(..)
            .partition(|(deadline, _)| *deadline <= now);
        self.timers = later;
        self.arm()?;
        Ok(due
            .into_iter()
            .map(|(_, timer)| Event::TimerFired(timer))
            .collect())
    }

    fn arm(&self) -> io::Result<()> {
        let earliest = self.timers.iter().map(|(deadline, _)| *deadline).min();
        let wait = earliest.map(|deadline| {
            deadline
                .saturating_duration_since(Instant::now())
                .max(EARLIEST_TIMER)
        });
        let value = wait.map(timespec).unwrap_or(libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        });
        let setting = libc::itimerspec {
            it_interval: libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            it_value: value,
        };
        // SAFETY: setting is an initialised itimerspec, and the old one is not asked for.
        system::check(unsafe {
            libc::timerfd_settime(self.clock.as_raw_fd(), 0, &setting, std::ptr::null_mut())
        })
        .map(drop)
    }
}

fn timespec(wait: Duration) -> libc::timespec {
    libc::timespec {
        tv_sec: libc::time_t::try_from(wait.as_secs()).unwrap_or(libc::time_t::MAX),
        tv_nsec: libc::c_long::from(wait.subsec_nanos()),
    }
}

fn no_processes_left() -> Option<Event> {
    let none_left = !system::has_children();
    none_left.then_some(Event::NoProcessesLeft)
}

fn readable(descriptor: &OwnedFd) -> libc::pollfd {
    libc::pollfd {
        fd: descriptor.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    }
}

fn spawn(service: Service) -> Event {
    let spawned = match service {
        Service::Devices => devices::spawn_manager(),
        Service::Node => node::spawn(),
        Service::Desktop => desktop::spawn(),
    };
    match spawned {
        Ok(pid) => Event::Spawned {
            service,
            pid,
            at: Instant::now(),
        },
        Err(error) => Event::SpawnFailed {
            service,
            reason: error.to_string(),
        },
    }
}

fn interrupted_or(error: io::Error) -> io::Result<Vec<Event>> {
    let interrupted = error.kind() == io::ErrorKind::Interrupted;
    match interrupted {
        true => Ok(Vec::new()),
        false => Err(error),
    }
}
