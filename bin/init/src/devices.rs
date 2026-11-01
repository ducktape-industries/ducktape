//! Devices as the kernel announces them: block partitions by GPT name and ethernet links, found
//! in sysfs or awaited as uevents.

use std::fs;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::system;

const UEVENT_BUFFER_SIZE: usize = 2048;
const NOTIFY_BUFFER_SIZE: usize = 4096;
const MANAGER: &str = "/usr/lib/systemd/systemd-udevd";
const MANAGER_CONTROL: &str = "/usr/bin/udevadm";
const READY_SOCKET: &str = "/run/ducktape-init/notify";
const SETTLING: [&[&str]; 3] = [
    &["trigger", "--type=subsystems", "--action=add"],
    &["trigger", "--type=devices", "--action=add"],
    &["settle"],
];

pub fn start_manager() -> io::Result<i32> {
    let socket = Path::new(READY_SOCKET);
    if let Some(folder) = socket.parent() {
        fs::create_dir_all(folder)?;
    }
    let _ = fs::remove_file(socket);
    let ready = UnixDatagram::bind(socket)?;
    let pid = spawn_manager_notifying(Some(socket))?;
    wait_until_ready(&ready, pid)?;
    for arguments in SETTLING {
        control(arguments)?;
    }
    Ok(pid)
}

pub fn spawn_manager() -> io::Result<i32> {
    spawn_manager_notifying(None)
}

fn spawn_manager_notifying(ready: Option<&Path>) -> io::Result<i32> {
    let mut command = Command::new(MANAGER);
    if let Some(socket) = ready {
        command.env("NOTIFY_SOCKET", socket);
    }
    let child = command.spawn()?;
    i32::try_from(child.id()).map_err(io::Error::other)
}

fn wait_until_ready(ready: &UnixDatagram, pid: i32) -> io::Result<()> {
    // SAFETY: pidfd_open takes a pid and flags and returns a new descriptor or -1.
    let opened = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    let process = system::owned(libc::c_int::try_from(opened).map_err(io::Error::other)?)?;
    let mut buffer = [0u8; NOTIFY_BUFFER_SIZE];
    loop {
        let mut heard = [
            libc::pollfd {
                fd: ready.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: process.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: heard holds heard.len() pollfd entries for the call.
        let polled = unsafe { libc::poll(heard.as_mut_ptr(), heard.len() as libc::nfds_t, -1) };
        system::check(polled)?;
        let [notified, ended] = heard;
        let has_ended = ended.revents & libc::POLLIN != 0;
        if has_ended {
            return Err(io::Error::other("udevd ended before it was ready"));
        }
        let has_notified = notified.revents & libc::POLLIN != 0;
        if !has_notified {
            continue;
        }
        let received = ready.recv(&mut buffer)?;
        let says_ready = buffer[..received]
            .split(|byte| *byte == b'\n')
            .any(|line| line == b"READY=1");
        if says_ready {
            return Ok(());
        }
    }
}

fn control(arguments: &[&str]) -> io::Result<()> {
    let status = Command::new(MANAGER_CONTROL).args(arguments).status()?;
    match status.success() {
        true => Ok(()),
        false => Err(io::Error::other(format!(
            "udevadm {} ended with {status}",
            arguments.join(" ")
        ))),
    }
}

pub struct Uevents {
    socket: OwnedFd,
}

impl Uevents {
    pub fn open() -> io::Result<Self> {
        // SAFETY: socket only returns a new descriptor or -1.
        let socket = system::owned(unsafe {
            libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_DGRAM | libc::SOCK_CLOEXEC,
                libc::NETLINK_KOBJECT_UEVENT,
            )
        })?;
        // SAFETY: sockaddr_nl is plain data, valid when zeroed.
        let mut address: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        address.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        address.nl_groups = 1;
        let length = std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t;
        // SAFETY: address is a sockaddr_nl of length bytes, alive for the call.
        system::check(unsafe {
            libc::bind(socket.as_raw_fd(), (&raw const address).cast(), length)
        })?;
        Ok(Self { socket })
    }

    pub fn wait_for<T>(&self, find: impl Fn() -> io::Result<Option<T>>) -> io::Result<T> {
        loop {
            if let Some(found) = find()? {
                return Ok(found);
            }
            self.next()?;
        }
    }

    fn next(&self) -> io::Result<()> {
        let mut buffer = [0u8; UEVENT_BUFFER_SIZE];
        // SAFETY: buffer is writable for its whole length.
        let received = unsafe {
            libc::recv(
                self.socket.as_raw_fd(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                0,
            )
        };
        let failed = received < 0;
        if !failed {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        let events_were_dropped = error.raw_os_error() == Some(libc::ENOBUFS);
        match events_were_dropped {
            true => Ok(()),
            false => Err(error),
        }
    }
}

pub fn partition_named(name: &str) -> io::Result<Option<PathBuf>> {
    for entry in fs::read_dir("/sys/class/block")? {
        let uevent = fs::read_to_string(entry?.path().join("uevent"))?;
        if let Some(device) = device_of_partition(&uevent, name) {
            return Ok(Some(device));
        }
    }
    Ok(None)
}

fn device_of_partition(uevent: &str, name: &str) -> Option<PathBuf> {
    let is_named = uevent
        .lines()
        .any(|line| line.strip_prefix("PARTNAME=") == Some(name));
    if !is_named {
        return None;
    }
    let device = uevent
        .lines()
        .find_map(|line| line.strip_prefix("DEVNAME="))?;
    Some(Path::new("/dev").join(device))
}

pub fn first_ethernet() -> io::Result<Option<String>> {
    let mut links = Vec::new();
    for entry in fs::read_dir("/sys/class/net")? {
        let entry = entry?;
        let is_hardware = entry.path().join("device").exists();
        if is_hardware {
            links.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    Ok(links.into_iter().min())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_partition_is_found_by_its_gpt_name() {
        let uevent = "MAJOR=253\nMINOR=2\nDEVNAME=vda2\nDEVTYPE=partition\nPARTN=2\nPARTNAME=ducktape-state\n";
        let device = device_of_partition(uevent, "ducktape-state");
        assert_eq!(device, Some(PathBuf::from("/dev/vda2")));
    }

    #[test]
    fn another_partition_is_not() {
        let uevent = "DEVNAME=vda1\nDEVTYPE=partition\nPARTNAME=EFI system\n";
        assert_eq!(device_of_partition(uevent, "ducktape-state"), None);
    }
}
