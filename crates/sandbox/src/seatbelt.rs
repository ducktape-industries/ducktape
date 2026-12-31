//! The Seatbelt profile for `Rules`: deny everything, then what any macOS process and its build
//! tools read and ask of the system to start, read and execute beneath `read`, all of it beneath
//! `write`, outbound TCP to each port in `connect` or any IP socket on the host's network, TCP served
//! on the loopback where it may listen, and signals inside the sandbox.
use std::path::Path;

use crate::{Net, Refused, Rules};

const NAME_SERVER_PORT: u16 = 53;
const NAME_SERVER_SOCKET: &str = "/private/var/run/mDNSResponder";
const BASE: [&str; 17] = [
    "(version 1)",
    "(deny default)",
    "(allow process-fork)",
    "(allow signal (target same-sandbox))",
    "(allow process-info* (target same-sandbox))",
    "(allow sysctl-read)",
    "(allow file-read-metadata)",
    "(allow file-read-data (literal \"/\"))",
    "(allow ipc-posix-shm-read-data (ipc-posix-name \"apple.shm.notification_center\"))",
    "(allow file-read* file-write-data file-ioctl (literal \"/dev/dtracehelper\"))",
    "(allow file-read* file-write-data (literal \"/dev/null\"))",
    "(allow file-read* file-write-data (literal \"/dev/zero\"))",
    "(allow file-read* (literal \"/dev/autofs_nowait\"))",
    "(allow file-read* (literal \"/dev/random\"))",
    "(allow file-read* (literal \"/dev/urandom\"))",
    "(allow file-read* file-write-data (subpath \"/dev/fd\"))",
    "(allow ipc-posix-shm-read-data (ipc-posix-name-prefix \"apple.cfprefs.\"))",
];
pub(crate) const SYSTEM_FOLDERS: [&str; 12] = [
    "/bin",
    "/sbin",
    "/usr/bin",
    "/usr/sbin",
    "/usr/lib",
    "/usr/libexec",
    "/usr/share",
    "/System",
    "/Library/Apple/System/Library/PrivateFrameworks",
    "/private/etc",
    "/private/var/db/dyld",
    "/private/var/select",
];
const HOST: [&str; 3] = [
    "(allow network-outbound (remote ip \"*:*\"))",
    "(allow network-bind (local ip \"*:*\"))",
    "(allow network-inbound (local ip \"*:*\"))",
];
const SERVED: [&str; 2] = [
    "(allow network-bind (local tcp \"localhost:*\"))",
    "(allow network-inbound (local tcp \"localhost:*\"))",
];
pub(crate) const TERMINAL_MAKER: &str = "/dev/ptmx";
const TERMINALS: [&str; 3] = [
    "(allow pseudo-tty)",
    "(allow file-read* file-write* file-ioctl (literal \"/dev/ptmx\"))",
    "(allow file-read* file-write* file-ioctl (require-all (regex #\"^/dev/ttys[0-9]+\") (extension \"com.apple.sandbox.pty\")))",
];
const SYSTEM_FILES: [&str; 2] = [
    "/private/var/db/xcode_select_link",
    "/Library/Preferences/com.apple.dt.Xcode.plist",
];
const SERVICES: [&str; 12] = [
    "com.apple.system.opendirectoryd.libinfo",
    "com.apple.system.opendirectoryd.membership",
    "com.apple.bsd.dirhelper",
    "com.apple.system.notification_center",
    "com.apple.system.logger",
    "com.apple.logd",
    "com.apple.diagnosticd",
    "com.apple.cfprefsd.daemon",
    "com.apple.cfprefsd.agent",
    "com.apple.trustd",
    "com.apple.trustd.agent",
    "com.apple.mobileassetd.v2",
];

pub fn profile(rules: &Rules) -> Result<String, Refused> {
    let mut lines: Vec<String> = BASE.iter().map(|line| (*line).to_owned()).collect();
    lines.extend(system());
    for path in &rules.read {
        let at = beneath(path)?;
        lines.push(format!(
            "(allow file-read* file-map-executable process-exec {at})"
        ));
    }
    for path in &rules.write {
        if path == Path::new(TERMINAL_MAKER) {
            lines.extend(TERMINALS.map(str::to_owned));
            continue;
        }
        let at = beneath(path)?;
        lines.push(format!(
            "(allow file* file-map-executable process-exec {at})"
        ));
    }
    lines.extend(network(&rules.net)?);
    Ok(lines.join("\n"))
}

fn system() -> Vec<String> {
    let folders = SYSTEM_FOLDERS
        .iter()
        .map(|folder| format!("(subpath \"{folder}\")"));
    let files = SYSTEM_FILES
        .iter()
        .map(|file| format!("(literal \"{file}\")"));
    let read = folders
        .chain(files)
        .map(|at| format!("(allow file-read* file-map-executable process-exec {at})"));
    read.chain(SERVICES.into_iter().map(service)).collect()
}

pub(crate) fn service(named: &str) -> String {
    format!("(allow mach-lookup (global-name \"{named}\"))")
}

fn network(net: &Net) -> Result<Vec<String>, Refused> {
    let (connect, listen) = match net {
        Net::Own => return Err(Refused::NoOwnNetwork),
        Net::Host => {
            let mut lines: Vec<String> = HOST.iter().map(|line| (*line).to_owned()).collect();
            lines.push(format!(
                "(allow network-outbound (literal \"{NAME_SERVER_SOCKET}\"))"
            ));
            return Ok(lines);
        }
        Net::Ports {
            connect, listen, ..
        } => (connect, *listen),
    };
    let mut lines: Vec<String> = (connect.iter())
        .map(|port| format!("(allow network-outbound (remote tcp \"*:{port}\"))"))
        .collect();
    let resolves_names = connect.contains(&NAME_SERVER_PORT);
    if resolves_names {
        lines.push(format!(
            "(allow network-outbound (literal \"{NAME_SERVER_SOCKET}\"))"
        ));
    }
    if listen {
        lines.extend(SERVED.map(str::to_owned));
    }
    Ok(lines)
}

fn beneath(path: &Path) -> Result<String, Refused> {
    let resolved = std::fs::canonicalize(path).map_err(|error| Refused::Unopened {
        path: path.to_path_buf(),
        error,
    })?;
    let text = resolved.to_str().ok_or_else(|| Refused::NotUtf8 {
        path: path.to_path_buf(),
    })?;
    let quoted = text.replace('\\', "\\\\").replace('"', "\\\"");
    let filter = match resolved.is_dir() {
        true => "subpath",
        false => "literal",
    };
    Ok(format!("({filter} \"{quoted}\")"))
}

#[cfg(test)]
mod tests {
    use super::profile;
    use crate::{Net, Refused, Rules};

    fn unescaped_quotes(line: &str) -> usize {
        let mut count = 0;
        let mut escaped = false;
        for character in line.chars() {
            match (escaped, character) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => count += 1,
                (false, _) => {}
            }
        }
        count
    }

    #[test]
    fn a_profile_denies_everything_first_and_opens_only_its_ports() {
        let root = tempfile::tempdir().unwrap();
        let rules = Rules {
            read: vec![root.path().to_path_buf()],
            write: Vec::new(),
            net: Net::Ports {
                connect: vec![443],
                peers: Vec::new(),
                listen: false,
            },
        };
        let made = profile(&rules).unwrap();
        let lines: Vec<&str> = made.lines().collect();
        assert_eq!(lines[..2], ["(version 1)", "(deny default)"]);
        let network: Vec<&str> = made
            .lines()
            .filter(|line| line.contains("network"))
            .collect();
        assert_eq!(network, ["(allow network-outbound (remote tcp \"*:443\"))"]);
        let resolves_names = made.contains("mDNSResponder");
        assert!(!resolves_names, "{made}");
        let signals: Vec<&str> = made
            .lines()
            .filter(|line| line.contains("signal"))
            .collect();
        assert_eq!(signals, ["(allow signal (target same-sandbox))"]);
    }

    #[test]
    fn a_profile_opens_no_service_that_starts_a_process_or_answers_keys_outside_it() {
        let made = profile(&Rules::default()).unwrap();
        let services: Vec<&str> = made
            .lines()
            .filter(|line| line.contains("mach-lookup"))
            .collect();
        assert!(!services.is_empty(), "{made}");
        let outside = [
            "launchservicesd",
            "lsd",
            "CoreSimulator",
            "launchd",
            "xpc.smd",
            "SecurityServer",
            "securityd",
        ];
        for line in services {
            let reaches = outside.iter().any(|service| line.contains(service));
            assert!(!reaches, "{line}");
        }
        let writes_outside = made.lines().any(|line| line.starts_with("(allow file* "));
        assert!(!writes_outside, "{made}");
    }

    #[test]
    fn a_profile_opens_no_preferences_of_the_accounts_other_programs() {
        let made = profile(&Rules::default()).unwrap();
        assert!(!made.contains("user-preference"), "{made}");
    }

    #[test]
    fn a_profile_lets_xcrun_find_and_run_the_metal_toolchain() {
        let made = profile(&Rules::default()).unwrap();
        let needed = [
            "(allow file-read* file-write-data (literal \"/dev/null\"))",
            "(allow file-read* file-map-executable process-exec (subpath \"/Library/Apple/System/Library/PrivateFrameworks\"))",
            "(allow mach-lookup (global-name \"com.apple.mobileassetd.v2\"))",
        ];
        for line in needed {
            assert!(made.lines().any(|made| made == line), "{line} in {made}");
        }
    }

    #[test]
    fn a_profile_opens_the_special_files_every_macos_process_opens_at_start() {
        let made = profile(&Rules::default()).unwrap();
        let needed = [
            "(allow file-read* (literal \"/dev/autofs_nowait\"))",
            "(allow file-read* (literal \"/dev/random\"))",
            "(allow file-read* (literal \"/dev/urandom\"))",
            "(allow file-read* file-write-data (literal \"/dev/null\"))",
            "(allow file-read* file-write-data (literal \"/dev/zero\"))",
            "(allow file-read* file-write-data (subpath \"/dev/fd\"))",
            "(allow file-read* file-write-data file-ioctl (literal \"/dev/dtracehelper\"))",
        ];
        for line in needed {
            assert!(made.lines().any(|made| made == line), "{line} in {made}");
        }
    }

    #[test]
    fn a_profile_reaches_the_name_server_only_where_connect_lists_53() {
        let rules = Rules {
            read: Vec::new(),
            write: Vec::new(),
            net: Net::Ports {
                connect: vec![53],
                peers: Vec::new(),
                listen: false,
            },
        };
        let made = profile(&rules).unwrap();
        let socket = "(allow network-outbound (literal \"/private/var/run/mDNSResponder\"))";
        assert!(made.lines().any(|line| line == socket), "{made}");
    }

    #[test]
    fn a_profile_serves_on_the_loopback_only_where_it_may_listen_and_reaches_nothing_more() {
        let networked = |listen| {
            let rules = Rules {
                read: Vec::new(),
                write: Vec::new(),
                net: Net::Ports {
                    connect: vec![443],
                    peers: Vec::new(),
                    listen,
                },
            };
            let made = profile(&rules).unwrap();
            let lines = made.lines().filter(|line| line.contains("network"));
            lines.map(str::to_owned).collect::<Vec<String>>()
        };
        let reached = "(allow network-outbound (remote tcp \"*:443\"))";
        assert_eq!(networked(false), [reached]);
        let [bound, answered] = super::SERVED;
        assert_eq!(networked(true), [reached, bound, answered]);
    }

    #[test]
    fn a_profile_opens_the_terminals_made_inside_it_and_no_other_and_only_where_write_names_their_maker()
     {
        let opened = |write: Vec<std::path::PathBuf>| {
            let rules = Rules {
                read: Vec::new(),
                write,
                net: Net::default(),
            };
            let made = profile(&rules).unwrap();
            let of_terminals = |line: &&str| line.contains("tty") | line.contains("ptmx");
            let lines = made.lines().filter(of_terminals).map(str::to_owned);
            lines.collect::<Vec<String>>()
        };
        assert!(opened(Vec::new()).is_empty());
        let lines = opened(vec![super::TERMINAL_MAKER.into()]);
        assert_eq!(lines, super::TERMINALS);
        for line in lines.iter().filter(|line| line.contains("/dev/ttys")) {
            assert!(line.contains("com.apple.sandbox.pty"), "{line}");
        }
    }

    #[test]
    fn a_folder_reads_beneath_a_file_reads_itself_and_writing_allows_all_of_it() {
        let root = tempfile::tempdir().unwrap();
        let folder = std::fs::canonicalize(root.path()).unwrap();
        let file = folder.join("tool");
        std::fs::write(&file, "").unwrap();
        let rules = Rules {
            read: vec![folder.clone(), file.clone()],
            write: vec![folder.clone()],
            net: Net::default(),
        };
        let made = profile(&rules).unwrap();
        let (folder, file) = (folder.display(), file.display());
        let read_folder =
            format!("(allow file-read* file-map-executable process-exec (subpath \"{folder}\"))");
        let read_file =
            format!("(allow file-read* file-map-executable process-exec (literal \"{file}\"))");
        let write_folder =
            format!("(allow file* file-map-executable process-exec (subpath \"{folder}\"))");
        for line in [read_folder, read_file, write_folder] {
            assert!(made.lines().any(|made| made == line), "{line} in {made}");
        }
    }

    #[test]
    fn a_path_that_would_close_its_string_stays_one_path() {
        let root = tempfile::tempdir().unwrap();
        let sly = root.path().join("x\") (allow default) (\"");
        std::fs::create_dir_all(&sly).unwrap();
        let rules = Rules {
            read: vec![sly],
            write: Vec::new(),
            net: Net::default(),
        };
        let made = profile(&rules).unwrap();
        let opened = made
            .lines()
            .filter(|line| *line == "(allow default)")
            .count();
        assert_eq!(opened, 0, "{made}");
        let path_lines = made.lines().filter(|line| line.contains("subpath"));
        for line in path_lines {
            assert_eq!(unescaped_quotes(line), 2, "{line}");
        }
    }

    #[test]
    fn an_own_network_is_refused_for_seatbelt_has_none() {
        let rules = Rules {
            read: Vec::new(),
            write: Vec::new(),
            net: Net::Own,
        };
        assert!(matches!(profile(&rules), Err(Refused::NoOwnNetwork)));
    }

    #[test]
    fn the_hosts_network_reaches_any_ip_and_the_name_server_and_no_other_socket() {
        let rules = Rules {
            read: Vec::new(),
            write: Vec::new(),
            net: Net::Host,
        };
        let made = profile(&rules).unwrap();
        let reached = [
            "(allow network-outbound (remote ip \"*:*\"))",
            "(allow network-bind (local ip \"*:*\"))",
            "(allow network-inbound (local ip \"*:*\"))",
            "(allow network-outbound (literal \"/private/var/run/mDNSResponder\"))",
        ];
        for line in reached {
            assert!(made.lines().any(|made| made == line), "{line} in {made}");
        }
        let networked = made.lines().filter(|line| line.contains("network"));
        assert_eq!(networked.count(), reached.len(), "{made}");
    }

    #[test]
    fn a_path_that_is_not_there_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let rules = Rules {
            read: vec![root.path().join("nowhere")],
            write: Vec::new(),
            net: Net::default(),
        };
        let refused = profile(&rules).unwrap_err();
        assert!(matches!(refused, Refused::Unopened { .. }), "{refused}");
    }
}
