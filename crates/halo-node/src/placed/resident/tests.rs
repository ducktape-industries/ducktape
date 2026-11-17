use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use abi::role::halo::{Resident, ResidentFile, Residing, Stopped};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;

use super::{Gone, Launch, Placing, Residents};
use crate::placed::compute::group;

#[derive(Default)]
struct Bare {
    launched: AtomicUsize,
}

impl Launch for Bare {
    async fn launch(&self, _: &Placing<'_>, spec: &Resident) -> Result<(Child, PathBuf), String> {
        tokio::task::yield_now().await;
        self.launched.fetch_add(1, Ordering::SeqCst);
        let mut command = Command::new("sh");
        command.arg("-c").arg(&spec.args[0]).kill_on_drop(true);
        group::own_group(&mut command);
        let child = command.spawn().map_err(|error| error.to_string())?;
        Ok((child, PathBuf::new()))
    }
}

fn launched(residents: &Residents<Bare>) -> usize {
    residents.launch.launched.load(Ordering::SeqCst)
}

fn spec(script: &str) -> Resident {
    Resident {
        name: "sing-box".to_owned(),
        program: abi::BlobId::Sha256([0; 32]),
        args: vec![script.to_owned()],
        files: vec![ResidentFile {
            name: "config.json".to_owned(),
            bytes: b"{}".to_vec(),
        }],
    }
}

fn placing(gone: &mpsc::UnboundedSender<Gone>) -> Placing<'_> {
    Placing {
        placement: 7,
        folder: Path::new("/nowhere"),
        listen: &[],
        gone,
    }
}

const STOPPED: Stopped = Stopped {
    stopped: true,
    exit_code: None,
    signal: None,
};

const SLEEP: &str = "exec sleep 1000";

fn started(kept: &Residing) -> bool {
    matches!(kept, Residing::Started { .. })
}

#[tokio::test]
async fn a_resident_that_ends_by_itself_is_told_gone_with_its_placement() {
    let (gone, mut told) = mpsc::unbounded_channel();
    let residents = Residents::new(Bare::default());
    residents
        .keep(placing(&gone), spec("exit 3"))
        .await
        .unwrap();
    let heard = told.recv().await.unwrap();
    assert_eq!(heard.placement, 7);
    assert!(heard.why.contains("ended by itself"), "{}", heard.why);
}

#[tokio::test]
async fn the_same_spec_leaves_the_running_resident_as_it_is() {
    let (gone, mut told) = mpsc::unbounded_channel();
    let residents = Residents::new(Bare::default());
    let first = residents.keep(placing(&gone), spec(SLEEP)).await.unwrap();
    assert!(started(&first), "{first:?}");
    let again = residents.keep(placing(&gone), spec(SLEEP)).await.unwrap();
    assert_eq!(again, Residing::Left);
    assert_eq!(launched(&residents), 1);
    assert!(told.try_recv().is_err());
}

#[tokio::test]
async fn other_files_start_the_resident_again_without_telling_it_gone() {
    let (gone, mut told) = mpsc::unbounded_channel();
    let residents = Residents::new(Bare::default());
    residents.keep(placing(&gone), spec(SLEEP)).await.unwrap();
    let mut changed = spec(SLEEP);
    changed.files[0].bytes = b"{\"users\":[]}".to_vec();
    let again = residents.keep(placing(&gone), changed).await.unwrap();
    assert!(matches!(again, Residing::Restarted { .. }), "{again:?}");
    assert_eq!(launched(&residents), 2);
    assert!(told.try_recv().is_err());
}

#[tokio::test]
async fn asks_at_once_for_one_resident_start_it_once() {
    let (gone, _told) = mpsc::unbounded_channel();
    let residents = Residents::new(Bare::default());
    let (one, other) = tokio::join!(
        residents.keep(placing(&gone), spec(SLEEP)),
        residents.keep(placing(&gone), spec(SLEEP)),
    );
    let answers = [one.unwrap(), other.unwrap()];
    assert_eq!(answers.iter().filter(|kept| started(kept)).count(), 1);
    assert!(answers.contains(&Residing::Left), "{answers:?}");
    assert_eq!(launched(&residents), 1);
}

#[tokio::test]
async fn a_resident_that_ended_by_itself_stays_ended_until_retired() {
    let (gone, mut told) = mpsc::unbounded_channel();
    let residents = Residents::new(Bare::default());
    residents
        .keep(placing(&gone), spec("exit 0"))
        .await
        .unwrap();
    told.recv().await.unwrap();
    let refused = residents.keep(placing(&gone), spec(SLEEP)).await;
    let refusal = refused.unwrap_err();
    assert_eq!(refusal.reason, abi::reason::WRONG_STATE);
    assert_eq!(launched(&residents), 1);
    let retired = residents.retire(7, "sing-box".to_owned()).await;
    assert_eq!(retired.map(|stopped| stopped.stopped), Some(false));
    let fresh = residents.keep(placing(&gone), spec(SLEEP)).await.unwrap();
    assert!(started(&fresh), "{fresh:?}");
}

#[tokio::test]
async fn a_retired_resident_is_killed_and_told_stopped_never_gone() {
    let (gone, mut told) = mpsc::unbounded_channel();
    let residents = Residents::new(Bare::default());
    residents.keep(placing(&gone), spec(SLEEP)).await.unwrap();
    let name = || "sing-box".to_owned();
    assert_eq!(residents.retire(7, name()).await, Some(STOPPED));
    assert!(told.try_recv().is_err());
    assert_eq!(residents.retire(7, name()).await, None);
    assert_eq!(residents.retire(8, name()).await, None);
}

#[tokio::test]
async fn letting_go_keeps_only_the_residents_of_running_placements() {
    let (gone, _told) = mpsc::unbounded_channel();
    let residents = Residents::new(Bare::default());
    let other = Placing {
        placement: 8,
        ..placing(&gone)
    };
    residents.keep(placing(&gone), spec(SLEEP)).await.unwrap();
    residents.keep(other, spec(SLEEP)).await.unwrap();
    residents.let_go(&BTreeSet::from([8]));
    let name = || "sing-box".to_owned();
    assert_eq!(residents.retire(7, name()).await, None);
    assert_eq!(residents.retire(8, name()).await, Some(STOPPED));
}

#[test]
fn a_resident_lives_only_under_a_single_folder_name() {
    assert!(super::component("exit").is_ok());
    for refused in ["", ".", "..", "a/b", "/abs"] {
        assert!(super::component(refused).is_err(), "{refused:?}");
    }
}
