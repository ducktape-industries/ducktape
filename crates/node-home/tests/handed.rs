// What a process is handed and hands on at, in one of its own: this test, started again by itself.
use std::fs::File;
use std::io::Read as _;
use std::net::{SocketAddr, TcpListener};
use std::os::fd::AsRawFd as _;
use std::process::{Command, Stdio};

use node_home::service::{hand_over, handed, reserves_what_it_hands_on_at};

const HANDED: &str = "NODE_HOME_TEST_HANDED";
const TEST: &str = "a_process_keeps_the_numbers_it_hands_on_at_whatever_it_was_handed";

fn takes(address: Option<SocketAddr>) {
    reserves_what_it_hands_on_at().unwrap();
    let handed = handed().unwrap();
    std::io::stdin().read_to_end(&mut Vec::new()).unwrap();
    assert_eq!(handed.hold.is_some(), address.is_some());
    let listens = handed.http.map(|http| http.local_addr().unwrap());
    assert_eq!(listens, address);
    drop(handed.hold);
    if let Some(address) = address {
        drop(TcpListener::bind(address).unwrap());
    }
    let opened = [(); 3].map(|()| File::open("/dev/null").unwrap());
    let opened = opened.each_ref().map(|file| file.as_raw_fd());
    assert!(opened.iter().all(|at| *at > 4), "{opened:?}");
}

#[test]
fn a_process_keeps_the_numbers_it_hands_on_at_whatever_it_was_handed() {
    if let Ok(address) = std::env::var(HANDED) {
        return takes(address.parse().ok());
    }
    for hands in [true, false] {
        let http = TcpListener::bind("127.0.0.1:0").unwrap();
        let said = match hands {
            true => http.local_addr().unwrap().to_string(),
            false => String::new(),
        };
        let mut process = Command::new("env");
        process
            .arg(format!("{HANDED}={said}"))
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--nocapture"])
            .stdin(Stdio::piped());
        if hands {
            hand_over(&mut process, &http, tempfile::tempfile().unwrap().into()).unwrap();
        }
        let mut running = process.spawn().unwrap();
        drop((process, http));
        drop(running.stdin.take());
        assert!(running.wait().unwrap().success(), "handed {said:?}");
    }
}
