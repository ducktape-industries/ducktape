//! The desktop session of desktop mode: cage, a kiosk Wayland compositor, showing the ducktape
//! app on the whole display, its log on the console beside every other service's.

use std::fs;
use std::io;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::Command;

const COMPOSITOR: &str = "/usr/bin/cage";
const APP: &str = "/opt/ducktape/ducktape-app";
const RUNTIME: &str = "/run/user/0";
const CONSOLE: &str = "/dev/console";
const CURSOR_THEME: &str = "DMZ-White";

pub fn spawn() -> io::Result<i32> {
    let home = Path::new(crate::STATE_MOUNT).join("home");
    log_to_console(&home)?;
    fs::create_dir_all(RUNTIME)?;
    fs::set_permissions(RUNTIME, fs::Permissions::from_mode(0o700))?;
    let child = Command::new(COMPOSITOR)
        .arg("--")
        .arg(APP)
        .env("HOME", &home)
        .env("XDG_RUNTIME_DIR", RUNTIME)
        .env("LIBSEAT_BACKEND", "noop")
        .env("XCURSOR_THEME", CURSOR_THEME)
        .env("PATH", "/usr/bin")
        .env("LANG", "C.UTF-8")
        .spawn()?;
    i32::try_from(child.id()).map_err(io::Error::other)
}

fn log_to_console(home: &Path) -> io::Result<()> {
    let folder = home.join(".local/state/ducktape");
    fs::create_dir_all(&folder)?;
    let log = folder.join("app.log");
    let goes_to_console = fs::read_link(&log).is_ok_and(|target| target == Path::new(CONSOLE));
    if goes_to_console {
        return Ok(());
    }
    let _ = fs::remove_file(&log);
    symlink(CONSOLE, &log)
}
