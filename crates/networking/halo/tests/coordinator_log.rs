//! What a coordinator's log says of a device that came and left: that a link ended, and not whose.
//! The subscriber is this process's own, so the test stands alone in its file.

use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use commonware_runtime::{Runner as _, Supervisor as _, tokio as runtime};
use finding::{Answer, Ask, Named, Turned};
use halo::{Carries, Config, Coordinator, Halo, Introducer, Queues, Seat};
use std::net::UdpSocket;
use std::sync::Arc;
use tokio::sync::mpsc;

const CARRIES: Carries = Carries {
    at_once: 0,
    bytes_each: 0,
    bytes_a_day: 0,
};

struct Line(mpsc::UnboundedSender<String>);

impl std::io::Write for Line {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let _ = self.0.send(String::from_utf8_lossy(bytes).into_owned());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_coordinator_says_that_a_link_ended_and_not_whose() {
    let (said, mut log) = mpsc::unbounded_channel();
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || Line(said.clone()))
        .init();
    runtime::Runner::default().start(|context| async move {
        let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        let at = udp.local_addr().unwrap().to_string();
        let (identity, device) = (PrivateKey::from_seed(1), PrivateKey::from_seed(2));
        let (coordinator, device_key) = (identity.public_key(), device.public_key());
        let _coordinating = Coordinator::start(
            &context.child("coordinator"),
            identity,
            udp.into(),
            Introducer::unkept(CARRIES),
        )
        .unwrap();
        let config = Config {
            egress_bytes_per_sec: None,
            udp: UdpSocket::bind("127.0.0.1:0").unwrap().into(),
            door: None,
            queues: Queues::default(),
            reach: halo::reach::Https::shared(),
            admission: None,
            connections: Arc::default(),
            lanes: None,
        };
        let halo = Halo::start(&context.child("device"), device, config).unwrap();
        halo.coordinate([Seat {
            key: coordinator.clone(),
            halo: Some(at),
            https: None,
            validator: false,
        }]);
        halo.linked(&coordinator).await;
        let mut asking = halo.asking(&coordinator).await.unwrap();
        let unknown = Ask::Find {
            network: Named::Whole([0; 32]),
            since: None,
        };
        assert_eq!(
            asking.ask(&unknown).await.unwrap(),
            Answer::Not(Turned::Unknown),
            "a coordinator answers over a link it holds itself, and only one it held can end there"
        );
        halo.coordinate([]);
        let coordinator = coordinator.to_string();
        let line = loop {
            let line = log.recv().await.unwrap();
            let ended = line.contains("halo lost a link");
            let the_devices_own = line.contains(&coordinator);
            if let (true, false) = (ended, the_devices_own) {
                break line;
            }
        };
        assert!(!line.contains(&device_key.to_string()), "{line}");
        assert!(!line.contains("peer"), "{line}");
    });
}
