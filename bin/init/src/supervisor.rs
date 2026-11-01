//! The supervisor: one state machine over the services PID 1 keeps running (the device manager,
//! the node and, in desktop mode, the desktop session), fed by signals, node.toml, reaped children and its timers.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::io;
use std::time::{Duration, Instant};

use crate::mode::Mode;
use crate::node;
use crate::system::Exit;
use crate::world::World;

const SERVICES: [Service; 3] = [Service::Devices, Service::Node, Service::Desktop];
const FIRST_RESTART_DELAY: Duration = Duration::from_millis(100);
const LAST_RESTART_DELAY: Duration = Duration::from_secs(64);
const STOP_BOUND: Duration = Duration::from_secs(90);

/// A service PID 1 keeps running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
    /// udevd, which loads modules and names devices as they come.
    Devices,
    /// The ducktape node, once the workspace holds node.toml.
    Node,
    /// The compositor and the app on it, in desktop mode.
    Desktop,
}

impl Service {
    fn name(self) -> &'static str {
        match self {
            Service::Devices => "device manager",
            Service::Node => "node",
            Service::Desktop => "desktop session",
        }
    }
}

/// How often a service was spawned, and how many times in a row it failed to run steadily.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attempts {
    pub starts: u64,
    pub failures: u32,
}

impl Attempts {
    const FIRST: Attempts = Attempts {
        starts: 1,
        failures: 0,
    };

    fn next(self, failed: bool) -> Attempts {
        let failures = match failed {
            true => self.failures.saturating_add(1),
            false => 0,
        };
        Attempts {
            starts: self.starts + 1,
            failures,
        }
    }

    fn delay(self) -> Duration {
        let factor = 1u32.checked_shl(self.failures).unwrap_or(u32::MAX);
        FIRST_RESTART_DELAY
            .saturating_mul(factor)
            .min(LAST_RESTART_DELAY)
    }

    fn is_reported(self) -> bool {
        self.starts.is_power_of_two()
    }
}

/// Where one service stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    /// Not running: waiting for its configuration, not wanted in this mode, or stopped.
    Idle,
    /// Being spawned.
    Starting(Attempts),
    /// Running as process pid since since.
    Running {
        pid: i32,
        since: Instant,
        attempts: Attempts,
    },
    /// Waiting out its restart delay.
    Delayed(Attempts),
}

/// What a timer the supervisor set is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timer {
    /// A delayed service is due to start again.
    Restart(Service),
    /// A stop has waited as long as it may.
    StopBound,
}

/// Every service's unit, and whether the machine is stopping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Machine {
    devices: Unit,
    node: Unit,
    desktop: Unit,
    stopping: bool,
    draining: bool,
}

impl Machine {
    pub fn with_devices(pid: i32, since: Instant) -> Self {
        Self {
            devices: Unit::Running {
                pid,
                since,
                attempts: Attempts::FIRST,
            },
            node: Unit::Idle,
            desktop: Unit::Idle,
            stopping: false,
            draining: false,
        }
    }

    fn unit(&self, service: Service) -> Unit {
        match service {
            Service::Devices => self.devices,
            Service::Node => self.node,
            Service::Desktop => self.desktop,
        }
    }

    fn with(&self, service: Service, unit: Unit) -> Self {
        let mut next = self.clone();
        match service {
            Service::Devices => next.devices = unit,
            Service::Node => next.node = unit,
            Service::Desktop => next.desktop = unit,
        }
        next
    }

    fn running(&self, pid: i32) -> Option<(Service, Instant, Attempts)> {
        SERVICES.into_iter().find_map(|service| {
            let Unit::Running {
                pid: running,
                since,
                attempts,
            } = self.unit(service)
            else {
                return None;
            };
            let is_it = running == pid;
            is_it.then_some((service, since, attempts))
        })
    }

    fn any_live(&self) -> bool {
        SERVICES
            .into_iter()
            .any(|service| matches!(self.unit(service), Unit::Starting(_) | Unit::Running { .. }))
    }

    fn running_pids(&self) -> Vec<(Service, i32)> {
        SERVICES
            .into_iter()
            .filter_map(|service| match self.unit(service) {
                Unit::Running { pid, .. } => Some((service, pid)),
                Unit::Idle | Unit::Starting(_) | Unit::Delayed(_) => None,
            })
            .collect()
    }
}

/// What the supervisor hears.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The supervisor started, with node.toml in the workspace or not, in this mode.
    Booted { node_configured: bool, mode: Mode },
    /// node.toml was written into the workspace.
    NodeConfigured,
    /// A service's process was spawned.
    Spawned {
        service: Service,
        pid: i32,
        at: Instant,
    },
    /// A service's process could not be spawned.
    SpawnFailed { service: Service, reason: String },
    /// A child of PID 1 ended.
    ProcessExited { pid: i32, exit: Exit, at: Instant },
    /// A timer the supervisor set ran out.
    TimerFired(Timer),
    /// The console or the kernel asked the machine to stop.
    StopRequested,
    /// PID 1 has no children left.
    NoProcessesLeft,
}

/// What the supervisor does, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Directive {
    /// Say a line on the console.
    Say(String),
    /// Spawn a service's process.
    Spawn(Service),
    /// Set a timer.
    After { delay: Duration, timer: Timer },
    /// Ask a process to stop.
    Stop { pid: i32 },
    /// End a process.
    Kill { pid: i32 },
    /// Ask every process but PID 1 to stop.
    EndRemaining,
    /// End every process but PID 1.
    KillRemaining,
    /// Flush, detach the state partition and power off.
    PowerOff,
}

pub struct Decision {
    next: Machine,
    directives: Vec<Directive>,
}

impl Decision {
    fn and(self, after: impl FnOnce(&Machine) -> Decision) -> Decision {
        let later = after(&self.next);
        let mut directives = self.directives;
        directives.extend(later.directives);
        Decision {
            next: later.next,
            directives,
        }
    }
}

pub fn run(machine: Machine, mode: Mode) -> io::Result<Infallible> {
    let mut world = World::open()?;
    let mut machine = machine;
    let mut pending = VecDeque::from([Event::Booted {
        node_configured: node::configured(),
        mode,
    }]);
    loop {
        while let Some(event) = pending.pop_front() {
            let decision = step(&machine, event);
            machine = decision.next;
            for directive in decision.directives {
                pending.extend(world.perform(directive)?);
            }
        }
        pending.extend(world.next_events()?);
    }
}

fn step(machine: &Machine, event: Event) -> Decision {
    match event {
        Event::Booted {
            node_configured,
            mode,
        } => on_booted(machine, node_configured, mode),
        Event::NodeConfigured => on_node_configured(machine),
        Event::Spawned { service, pid, at } => on_spawned(machine, service, pid, at),
        Event::SpawnFailed { service, reason } => on_spawn_failed(machine, service, reason),
        Event::ProcessExited { pid, exit, at } => on_process_exited(machine, pid, exit, at),
        Event::TimerFired(timer) => on_timer_fired(machine, timer),
        Event::StopRequested => on_stop_requested(machine),
        Event::NoProcessesLeft => on_no_processes_left(machine),
    }
}

fn stay(machine: &Machine) -> Decision {
    Decision {
        next: machine.clone(),
        directives: Vec::new(),
    }
}

fn say(machine: &Machine, line: String) -> Decision {
    Decision {
        next: machine.clone(),
        directives: vec![Directive::Say(line)],
    }
}

fn start(
    machine: &Machine,
    service: Service,
    attempts: Attempts,
    mut directives: Vec<Directive>,
) -> Decision {
    directives.push(Directive::Spawn(service));
    Decision {
        next: machine.with(service, Unit::Starting(attempts)),
        directives,
    }
}

fn delay(
    machine: &Machine,
    service: Service,
    attempts: Attempts,
    mut directives: Vec<Directive>,
) -> Decision {
    directives.push(Directive::After {
        delay: attempts.delay(),
        timer: Timer::Restart(service),
    });
    Decision {
        next: machine.with(service, Unit::Delayed(attempts)),
        directives,
    }
}

fn drain_once_stopped(next: Machine, mut directives: Vec<Directive>) -> Decision {
    let services_stopped = next.stopping && !next.any_live();
    let starts_draining = services_stopped && !next.draining;
    if !starts_draining {
        return Decision { next, directives };
    }
    let mut draining = next;
    draining.draining = true;
    directives.push(Directive::EndRemaining);
    Decision {
        next: draining,
        directives,
    }
}

fn on_no_processes_left(machine: &Machine) -> Decision {
    match machine.draining {
        true => Decision {
            next: machine.clone(),
            directives: vec![Directive::PowerOff],
        },
        false => stay(machine),
    }
}

fn standby_line() -> String {
    format!("standby: waiting for {}", node::config().display())
}

fn on_booted(machine: &Machine, node_configured: bool, mode: Mode) -> Decision {
    let desktop_started = match mode {
        Mode::Desktop => start(machine, Service::Desktop, Attempts::FIRST, Vec::new()),
        Mode::Server => stay(machine),
    };
    desktop_started.and(|machine| match node_configured {
        true => start(machine, Service::Node, Attempts::FIRST, Vec::new()),
        false => say(machine, standby_line()),
    })
}

fn on_node_configured(machine: &Machine) -> Decision {
    let is_waiting = machine.node == Unit::Idle && !machine.stopping;
    match is_waiting {
        true => {
            let written = Directive::Say(format!("{} written", node::config().display()));
            start(machine, Service::Node, Attempts::FIRST, vec![written])
        }
        false => stay(machine),
    }
}

fn on_spawned(machine: &Machine, service: Service, pid: i32, at: Instant) -> Decision {
    let Unit::Starting(attempts) = machine.unit(service) else {
        return stay(machine);
    };
    let running = Unit::Running {
        pid,
        since: at,
        attempts,
    };
    let mut directives = Vec::new();
    if attempts.is_reported() {
        directives.push(Directive::Say(format!(
            "{} running as process {pid}, start {}",
            service.name(),
            attempts.starts
        )));
    }
    if machine.stopping {
        directives.push(Directive::Stop { pid });
    }
    Decision {
        next: machine.with(service, running),
        directives,
    }
}

fn on_spawn_failed(machine: &Machine, service: Service, reason: String) -> Decision {
    let Unit::Starting(attempts) = machine.unit(service) else {
        return stay(machine);
    };
    if machine.stopping {
        return drain_once_stopped(machine.with(service, Unit::Idle), Vec::new());
    }
    let next = attempts.next(true);
    let mut directives = Vec::new();
    if attempts.is_reported() {
        directives.push(Directive::Say(format!(
            "the {} did not start: {reason}; trying again in {:?}",
            service.name(),
            next.delay()
        )));
    }
    delay(machine, service, next, directives)
}

fn on_process_exited(machine: &Machine, pid: i32, exit: Exit, at: Instant) -> Decision {
    let Some((service, since, attempts)) = machine.running(pid) else {
        return stay(machine);
    };
    if machine.stopping {
        return drain_once_stopped(machine.with(service, Unit::Idle), Vec::new());
    }
    let ran_steadily = at.saturating_duration_since(since) >= LAST_RESTART_DELAY;
    let next = attempts.next(!ran_steadily);
    let mut directives = Vec::new();
    if next.is_reported() {
        directives.push(Directive::Say(format!(
            "the {} exited with {exit}; starting it again in {:?}, start {}",
            service.name(),
            next.delay(),
            next.starts
        )));
    }
    delay(machine, service, next, directives)
}

fn on_timer_fired(machine: &Machine, timer: Timer) -> Decision {
    match timer {
        Timer::Restart(service) => on_restart_due(machine, service),
        Timer::StopBound => on_stop_bound(machine),
    }
}

fn on_restart_due(machine: &Machine, service: Service) -> Decision {
    let Unit::Delayed(attempts) = machine.unit(service) else {
        return stay(machine);
    };
    start(machine, service, attempts, Vec::new())
}

fn on_stop_bound(machine: &Machine) -> Decision {
    if !machine.stopping {
        return stay(machine);
    }
    let mut directives = Vec::new();
    for (service, pid) in machine.running_pids() {
        directives.push(Directive::Say(format!(
            "the {} did not stop within {STOP_BOUND:?}; killing process {pid}",
            service.name()
        )));
        directives.push(Directive::Kill { pid });
    }
    directives.push(Directive::KillRemaining);
    directives.push(Directive::PowerOff);
    Decision {
        next: machine.clone(),
        directives,
    }
}

fn on_stop_requested(machine: &Machine) -> Decision {
    if machine.stopping {
        return stay(machine);
    }
    let mut next = machine.clone();
    next.stopping = true;
    for service in SERVICES {
        let is_delayed = matches!(next.unit(service), Unit::Delayed(_));
        if is_delayed {
            next = next.with(service, Unit::Idle);
        }
    }
    let mut directives = Vec::new();
    for (service, pid) in machine.running_pids() {
        directives.push(Directive::Say(format!(
            "stopping the {}, process {pid}",
            service.name()
        )));
        directives.push(Directive::Stop { pid });
    }
    directives.push(Directive::After {
        delay: STOP_BOUND,
        timer: Timer::StopBound,
    });
    drain_once_stopped(next, directives)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEVICES: i32 = 2;

    fn booted_at() -> Instant {
        Instant::now()
    }

    fn standing_by(at: Instant) -> Machine {
        Machine::with_devices(DEVICES, at)
    }

    fn node_running(at: Instant, attempts: Attempts) -> Machine {
        standing_by(at).with(
            Service::Node,
            Unit::Running {
                pid: 7,
                since: at,
                attempts,
            },
        )
    }

    fn exited(pid: i32, at: Instant) -> Event {
        Event::ProcessExited {
            pid,
            exit: Exit::Status(1),
            at,
        }
    }

    #[test]
    fn a_server_without_node_toml_stands_by() {
        let booted = Event::Booted {
            node_configured: false,
            mode: Mode::Server,
        };
        let decision = step(&standing_by(booted_at()), booted);
        assert_eq!(decision.next.node, Unit::Idle);
        assert_eq!(decision.next.desktop, Unit::Idle);
        let says_standby = matches!(
            decision.directives.as_slice(),
            [Directive::Say(line)] if line.starts_with("standby")
        );
        assert!(says_standby);
    }

    #[test]
    fn a_desktop_starts_its_session_and_stands_by() {
        let booted = Event::Booted {
            node_configured: false,
            mode: Mode::Desktop,
        };
        let decision = step(&standing_by(booted_at()), booted);
        assert_eq!(decision.next.desktop, Unit::Starting(Attempts::FIRST));
        assert_eq!(
            decision.directives.first(),
            Some(&Directive::Spawn(Service::Desktop))
        );
        let says_standby = matches!(
            decision.directives.last(),
            Some(Directive::Say(line)) if line.starts_with("standby")
        );
        assert!(says_standby);
    }

    #[test]
    fn a_configured_workspace_starts_the_node_at_boot() {
        let booted = Event::Booted {
            node_configured: true,
            mode: Mode::Server,
        };
        let decision = step(&standing_by(booted_at()), booted);
        assert_eq!(decision.next.node, Unit::Starting(Attempts::FIRST));
        assert_eq!(decision.directives, vec![Directive::Spawn(Service::Node)]);
    }

    #[test]
    fn node_toml_written_in_standby_starts_the_node() {
        let decision = step(&standing_by(booted_at()), Event::NodeConfigured);
        assert_eq!(decision.next.node, Unit::Starting(Attempts::FIRST));
        assert_eq!(
            decision.directives.last(),
            Some(&Directive::Spawn(Service::Node))
        );
    }

    #[test]
    fn a_spawned_node_runs() {
        let at = booted_at();
        let starting = standing_by(at).with(Service::Node, Unit::Starting(Attempts::FIRST));
        let spawned = Event::Spawned {
            service: Service::Node,
            pid: 7,
            at,
        };
        let decision = step(&starting, spawned);
        assert_eq!(decision.next, node_running(at, Attempts::FIRST));
    }

    #[test]
    fn a_node_that_exits_at_once_starts_again_after_a_growing_delay() {
        let at = booted_at();
        let first = step(&node_running(at, Attempts::FIRST), exited(7, at));
        let failed_once = Attempts {
            starts: 2,
            failures: 1,
        };
        assert_eq!(first.next.node, Unit::Delayed(failed_once));
        let first_delay = Directive::After {
            delay: Duration::from_millis(200),
            timer: Timer::Restart(Service::Node),
        };
        assert_eq!(first.directives.last(), Some(&first_delay));
        let second = step(&node_running(at, failed_once), exited(7, at));
        let second_delay = Directive::After {
            delay: Duration::from_millis(400),
            timer: Timer::Restart(Service::Node),
        };
        assert_eq!(second.directives.last(), Some(&second_delay));
    }

    #[test]
    fn the_restart_delay_stops_growing_at_its_ceiling() {
        let many = Attempts {
            starts: 40,
            failures: 40,
        };
        assert_eq!(many.delay(), LAST_RESTART_DELAY);
    }

    #[test]
    fn a_node_that_ran_steadily_starts_again_at_the_first_delay() {
        let at = booted_at();
        let failing = Attempts {
            starts: 5,
            failures: 4,
        };
        let later = at + LAST_RESTART_DELAY;
        let decision = step(&node_running(at, failing), exited(7, later));
        let reset = Attempts {
            starts: 6,
            failures: 0,
        };
        assert_eq!(decision.next.node, Unit::Delayed(reset));
        assert_eq!(reset.delay(), FIRST_RESTART_DELAY);
    }

    #[test]
    fn a_due_restart_spawns_the_node() {
        let delayed = standing_by(booted_at()).with(
            Service::Node,
            Unit::Delayed(Attempts {
                starts: 2,
                failures: 1,
            }),
        );
        let decision = step(&delayed, Event::TimerFired(Timer::Restart(Service::Node)));
        assert_eq!(decision.directives, vec![Directive::Spawn(Service::Node)]);
    }

    #[test]
    fn a_failed_spawn_is_tried_again_after_a_delay() {
        let starting =
            standing_by(booted_at()).with(Service::Node, Unit::Starting(Attempts::FIRST));
        let failed = Event::SpawnFailed {
            service: Service::Node,
            reason: "Resource temporarily unavailable".to_owned(),
        };
        let decision = step(&starting, failed);
        let is_delayed = matches!(decision.next.node, Unit::Delayed(_));
        assert!(is_delayed);
        let sets_a_timer = matches!(
            decision.directives.last(),
            Some(Directive::After {
                timer: Timer::Restart(Service::Node),
                ..
            })
        );
        assert!(sets_a_timer);
    }

    #[test]
    fn restarts_are_reported_at_powers_of_two() {
        let at = booted_at();
        let fourth = Attempts {
            starts: 4,
            failures: 3,
        };
        let decision = step(&node_running(at, fourth), exited(7, at));
        let says_nothing = decision
            .directives
            .iter()
            .all(|directive| !matches!(directive, Directive::Say(_)));
        assert!(says_nothing);
    }

    #[test]
    fn an_orphan_exiting_changes_nothing() {
        let at = booted_at();
        let running = node_running(at, Attempts::FIRST);
        let decision = step(&running, exited(8, at));
        assert_eq!(decision.next, running);
        assert!(decision.directives.is_empty());
    }

    #[test]
    fn a_stop_waits_for_every_service_before_powering_off() {
        let at = booted_at();
        let stopping = step(&node_running(at, Attempts::FIRST), Event::StopRequested);
        assert!(stopping.directives.contains(&Directive::Stop { pid: 7 }));
        assert!(
            stopping
                .directives
                .contains(&Directive::Stop { pid: DEVICES })
        );
        assert!(!stopping.directives.contains(&Directive::PowerOff));
        let node_gone = step(&stopping.next, exited(7, at));
        assert!(!node_gone.directives.contains(&Directive::PowerOff));
        let all_gone = step(&node_gone.next, exited(DEVICES, at));
        assert_eq!(all_gone.directives, vec![Directive::EndRemaining]);
        let off = step(&all_gone.next, Event::NoProcessesLeft);
        assert_eq!(off.directives, vec![Directive::PowerOff]);
    }

    #[test]
    fn no_processes_left_outside_a_stop_changes_nothing() {
        let running = node_running(booted_at(), Attempts::FIRST);
        let decision = step(&running, Event::NoProcessesLeft);
        assert_eq!(decision.next, running);
        assert!(decision.directives.is_empty());
    }

    #[test]
    fn a_stop_that_outlives_its_bound_kills_and_powers_off() {
        let at = booted_at();
        let stopping = step(&node_running(at, Attempts::FIRST), Event::StopRequested);
        let bound = Directive::After {
            delay: STOP_BOUND,
            timer: Timer::StopBound,
        };
        assert!(stopping.directives.contains(&bound));
        let decision = step(&stopping.next, Event::TimerFired(Timer::StopBound));
        assert!(decision.directives.contains(&Directive::Kill { pid: 7 }));
        assert!(decision.directives.contains(&Directive::KillRemaining));
        assert_eq!(decision.directives.last(), Some(&Directive::PowerOff));
    }

    #[test]
    fn a_stop_drops_a_pending_restart() {
        let delayed = Machine {
            devices: Unit::Idle,
            node: Unit::Delayed(Attempts::FIRST),
            desktop: Unit::Idle,
            stopping: false,
            draining: false,
        };
        let decision = step(&delayed, Event::StopRequested);
        assert_eq!(decision.next.node, Unit::Idle);
        assert_eq!(decision.directives.last(), Some(&Directive::EndRemaining));
    }
}
