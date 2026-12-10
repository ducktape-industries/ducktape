//! Confinement on macOS: `/usr/bin/sandbox-exec` runs the command under the Seatbelt profile
//! built from `Rules`, so the system's own tool applies it and nothing runs between fork and exec.
use std::ffi::OsStr;
use std::process::Command;

use crate::{Backend, Refused, Rules, seatbelt};

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

#[derive(Clone)]
pub struct Confined {
    profile: String,
}

pub fn backend() -> Result<Backend, Refused> {
    std::fs::metadata(SANDBOX_EXEC).map_err(Refused::NoSeatbelt)?;
    Ok(Backend::Seatbelt)
}

impl Rules {
    pub fn confined(&self) -> Result<Confined, Refused> {
        backend()?;
        let profile = seatbelt::profile(self)?;
        Ok(Confined { profile })
    }
}

impl Confined {
    pub fn command(self, program: impl AsRef<OsStr>) -> Command {
        let mut command = Command::new(SANDBOX_EXEC);
        command.arg("-p").arg(self.profile).arg("--").arg(program);
        command
    }
}

#[cfg(test)]
mod tests {
    use std::net::{TcpListener, UdpSocket};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;

    use crate::{Net, Rules};

    const PROBE: &str = "SANDBOX_PROBE_UNIX";
    const EPERM: i32 = 1;

    fn system() -> Vec<PathBuf> {
        vec![std::env::current_exe().unwrap()]
    }

    fn developer() -> PathBuf {
        let found = std::process::Command::new("/usr/bin/xcode-select")
            .arg("-p")
            .output()
            .unwrap();
        let said = String::from_utf8(found.stdout).unwrap();
        let selected = std::fs::canonicalize(said.trim()).unwrap();
        let bundle = selected.ancestors().find(|folder| {
            folder
                .extension()
                .is_some_and(|extension| extension == "app")
        });
        bundle.unwrap_or(&selected).to_path_buf()
    }

    #[test]
    fn a_confined_shell_reads_its_own_descriptors_through_dev_fd() {
        let rules = Rules {
            read: system(),
            write: Vec::new(),
            net: Net::Ports {
                connect: Vec::new(),
                peers: Vec::new(),
                listen: false,
            },
        };
        let script = "echo kept | grep -xF -f <(echo kept); echo given | cat /dev/stdin";
        let ran = (rules.confined().unwrap())
            .command("/bin/bash")
            .args(["-c", script])
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&ran.stdout);
        assert_eq!(said, "kept\ngiven\n", "{ran:?}");
        assert!(ran.status.success(), "{ran:?}");
    }

    fn refusal<T>(made: std::io::Result<T>) -> Option<i32> {
        made.err().and_then(|error| error.raw_os_error())
    }

    #[test]
    fn a_confined_command_keeps_to_its_rules_and_reaches_only_its_ports() {
        let root = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(root.path()).unwrap();
        let (readable, writable, hidden) = (root.join("r"), root.join("w"), root.join("h"));
        for folder in [&readable, &writable, &hidden] {
            std::fs::create_dir_all(folder).unwrap();
            std::fs::write(folder.join("file"), "words").unwrap();
        }
        let allowed = TcpListener::bind("127.0.0.1:0").unwrap();
        let barred = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut read = system();
        read.push(readable.clone());
        let rules = Rules {
            read,
            write: vec![writable.clone(), PathBuf::from("/dev/null")],
            net: Net::Ports {
                connect: vec![allowed.local_addr().unwrap().port()],
                peers: Vec::new(),
                listen: false,
            },
        };
        let script = "cat \"$R/file\"; echo \" $?\"; echo x 2>/dev/null > \"$R/file\"; echo $?; \
                      echo made > \"$W/made\"; echo $?; cat \"$H/file\" 2>/dev/null; echo $?; \
                      nc -z 127.0.0.1 \"$A\" 2>/dev/null; echo $?; nc -z 127.0.0.1 \"$B\" 2>/dev/null; echo $?; \
                      kill -0 \"$OUTSIDE\" 2>/dev/null; echo $?";
        let confined = rules.confined().unwrap();
        let ran = confined
            .command("/bin/sh")
            .args(["-c", script])
            .env("R", &readable)
            .env("W", &writable)
            .env("H", &hidden)
            .env("A", allowed.local_addr().unwrap().port().to_string())
            .env("B", barred.local_addr().unwrap().port().to_string())
            .env("OUTSIDE", std::process::id().to_string())
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&ran.stdout);
        assert_eq!(said, "words 0\n1\n0\n1\n0\n1\n1\n", "{ran:?}");
        assert_eq!(
            std::fs::read_to_string(readable.join("file")).unwrap(),
            "words"
        );
        assert_eq!(
            std::fs::read_to_string(writable.join("made")).unwrap(),
            "made\n"
        );
    }

    #[test]
    fn a_confined_build_compiles_links_and_runs_with_the_developer_tools_it_reads() {
        let root = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(root.path()).unwrap();
        let tmp = root.join("tmp");
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(
            root.join("hello.c"),
            "#include <stdio.h>\nint main(void) { puts(\"built\"); return 0; }\n",
        )
        .unwrap();
        let mut read = system();
        read.push(developer());
        let rules = Rules {
            read,
            write: vec![root.clone(), PathBuf::from("/dev/null")],
            net: Net::default(),
        };
        let script = "xcrun --find clang >/dev/null && xcrun clang -c hello.c -o hello.o && \
                      xcrun clang hello.o -o hello && ./hello";
        let ran = rules
            .confined()
            .unwrap()
            .command("/bin/sh")
            .args(["-c", script])
            .current_dir(&root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &tmp)
            .env("TMPDIR", &tmp)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&ran.stdout);
        assert_eq!(said, "built\n", "{ran:?}");
    }

    #[test]
    #[ignore = "runs only confined, as probed runs it"]
    fn probe_sockets() {
        let Ok(socket) = std::env::var(PROBE) else {
            return;
        };
        let unix = refusal(UnixStream::connect(&socket));
        let udp = refusal(
            UdpSocket::bind("127.0.0.1:0").and_then(|udp| udp.send_to(b"x", "127.0.0.1:9")),
        );
        let listen = refusal(TcpListener::bind("127.0.0.1:0"));
        println!("probed {unix:?} {udp:?} {listen:?}");
    }

    fn probed(net: Net) -> std::process::Output {
        let root = tempfile::tempdir().unwrap();
        let socket = std::fs::canonicalize(root.path()).unwrap().join("s.sock");
        let _listening = UnixListener::bind(&socket).unwrap();
        let rules = Rules {
            read: system(),
            write: vec![PathBuf::from("/dev/null")],
            net,
        };
        rules
            .confined()
            .unwrap()
            .command(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "macos::tests::probe_sockets",
                "--ignored",
                "--nocapture",
            ])
            .env(PROBE, &socket)
            .output()
            .unwrap()
    }

    #[test]
    fn a_confined_command_makes_no_unix_or_udp_socket_and_no_listener() {
        let ran = probed(Net::default());
        let said = String::from_utf8_lossy(&ran.stdout);
        let refused = Some(EPERM);
        let expected = format!("probed {refused:?} {refused:?} {refused:?}");
        assert!(said.contains(&expected), "{ran:?}");
    }

    #[test]
    fn a_command_on_the_hosts_network_makes_udp_sockets_and_listeners_but_no_unix_socket() {
        let ran = probed(Net::Host);
        let said = String::from_utf8_lossy(&ran.stdout);
        let expected = format!("probed {:?} None None", Some(EPERM));
        assert!(said.contains(&expected), "{ran:?}");
    }
}
