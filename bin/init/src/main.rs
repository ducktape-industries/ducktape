//! ducktape-init, PID 1 of a Ducktape OS image: it switches to the system partition, mounts the
//! state partition, settles devices, keeps the network configured and supervises the machine's services.

mod desktop;
mod devices;
mod dhcp;
mod link;
mod mode;
mod network;
mod node;
mod supervisor;
mod system;
mod world;

use std::io::{self, Write};
use std::time::Instant;

use mode::Mode;
use supervisor::Machine;

pub const SYSTEM_PARTITION: &str = "ducktape-system";
pub const STATE_PARTITION: &str = "ducktape-state";
pub const STATE_MOUNT: &str = "/state";

fn main() {
    match boot() {
        Ok((machine, mode)) => {
            let Err(error) = supervisor::run(machine, mode);
            say(&format!("supervisor stopped: {error}"));
        }
        Err(error) => {
            say(&format!("halted: {error}"));
            if let Err(error) = system::wait_for_stop() {
                say(&format!("no stop can be heard: {error}"));
            }
        }
    }
    system::power_off()
}

fn boot() -> io::Result<(Machine, Mode)> {
    system::block_supervised_signals()?;
    system::mount_kernel_filesystems()?;
    system::disable_ctrl_alt_del()?;
    let uevents = devices::Uevents::open()?;
    let system_partition = uevents.wait_for(|| devices::partition_named(SYSTEM_PARTITION))?;
    let state = uevents.wait_for(|| devices::partition_named(STATE_PARTITION))?;
    drop(uevents);
    system::switch_root(&system_partition, &state)?;
    say(&format!(
        "system {} on /, state {} on {STATE_MOUNT}",
        system_partition.display(),
        state.display()
    ));
    let mode = mode::read()?;
    let manager = devices::start_manager()?;
    let since = Instant::now();
    say("devices settled");
    network::keep_configured()?;
    let key = node::key()?;
    say(&format!("node key {} {}", key.public, key.origin));
    say(&format!("mode {mode}"));
    Ok((Machine::with_devices(manager, since), mode))
}

pub fn say(line: &str) {
    let mut console = io::stdout().lock();
    let _ = writeln!(console, "ducktape-init: {line}");
    let _ = console.flush();
}
