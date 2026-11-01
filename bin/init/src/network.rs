//! The network: the machine's first ethernet link, kept configured from DHCP leases for as long
//! as PID 1 runs, and set up again after any error.

use std::convert::Infallible;
use std::fs;
use std::io;
use std::net::Ipv4Addr;
use std::thread;
use std::time::{Duration, Instant};

use crate::devices::{self, Uevents};
use crate::dhcp::{self, Asked, Client, Lease, Renewal};
use crate::link;

const RESOLVER: &str = "/run/resolv.conf";
const RETRY_PAUSE: Duration = Duration::from_secs(10);

pub fn keep_configured() -> io::Result<()> {
    link::up("lo")?;
    let uevents = Uevents::open()?;
    thread::Builder::new()
        .name("network".to_owned())
        .spawn(move || configure_forever(&uevents))?;
    Ok(())
}

fn configure_forever(uevents: &Uevents) -> Infallible {
    loop {
        let Err(error) = keep_link(uevents);
        crate::say(&format!(
            "network: {error}; setting it up again in {RETRY_PAUSE:?}"
        ));
        thread::sleep(RETRY_PAUSE);
    }
}

fn keep_link(uevents: &Uevents) -> io::Result<Infallible> {
    let interface = uevents.wait_for(devices::first_ethernet)?;
    link::up(&interface)?;
    let client = dhcp::Client::open(&interface, link::hardware_address(&interface)?)?;
    loop {
        let lease = client.acquire()?;
        let held = apply(&interface, &lease).and_then(|()| hold(&client, &interface, lease));
        if let Err(error) = held {
            let _ = link::unconfigure(&interface);
            return Err(error);
        }
    }
}

fn hold(client: &Client, interface: &str, granted: Lease) -> io::Result<()> {
    let mut lease = granted;
    loop {
        let Some(times) = lease.times() else {
            park_forever()
        };
        sleep_until(times.renew_at);
        let renewal = match client.renew(&lease, Asked::Server, times.rebind_at)? {
            Renewal::Unanswered => client.renew(&lease, Asked::Everyone, times.expires_at)?,
            answered => answered,
        };
        let Renewal::Renewed(renewed) = renewal else {
            link::unconfigure(interface)?;
            crate::say(&format!(
                "network {interface} lease of {} ended",
                lease.address
            ));
            return Ok(());
        };
        let moved = !renewed.configures_like(&lease);
        if moved {
            link::unconfigure(interface)?;
            apply(interface, &renewed)?;
        }
        lease = renewed;
    }
}

fn apply(interface: &str, lease: &Lease) -> io::Result<()> {
    link::configure(interface, lease.address, lease.netmask, lease.router)?;
    write_resolver(&lease.name_servers)?;
    crate::say(&describe(interface, lease));
    Ok(())
}

fn sleep_until(deadline: Instant) {
    thread::sleep(deadline.saturating_duration_since(Instant::now()));
}

fn park_forever() -> ! {
    loop {
        thread::park();
    }
}

fn describe(interface: &str, lease: &Lease) -> String {
    let route = lease
        .router
        .map(|router| format!(" via {router}"))
        .unwrap_or_default();
    format!(
        "network {interface} {}/{}{route}",
        lease.address,
        lease.prefix()
    )
}

fn write_resolver(servers: &[Ipv4Addr]) -> io::Result<()> {
    let has_servers = !servers.is_empty();
    if !has_servers {
        return Ok(());
    }
    let lines: String = servers
        .iter()
        .map(|server| format!("nameserver {server}\n"))
        .collect();
    fs::write(RESOLVER, lines)
}
