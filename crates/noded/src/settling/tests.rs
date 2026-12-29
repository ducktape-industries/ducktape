use abi::version::Version;
use host::protocol::{Activation, CURRENT, OLDEST, Schedule};
use node::{Form, Settled};

use super::Settling;

fn at(height: u64) -> Settled {
    Settled {
        height,
        root: [height as u8; 32],
    }
}

fn current() -> Schedule {
    Schedule::initial(Activation {
        version: CURRENT,
        from: 0,
    })
}

#[tokio::test]
async fn a_height_already_applied_answers_its_root_and_the_newest_is_the_tip() {
    let settling = Settling::new(at(3), current());
    settling.applied(at(4), 0, current());
    assert_eq!(settling.at(3).await, Some(at(3).root));
    assert_eq!(settling.tip(), Some(at(4)));
}

#[tokio::test]
async fn a_height_not_yet_applied_answers_once_the_writer_applies_it() {
    let settling = std::sync::Arc::new(Settling::new(at(3), current()));
    let waiting = tokio::spawn({
        let settling = settling.clone();
        async move { settling.at(5).await }
    });
    settling.applied(at(4), 0, current());
    settling.applied(at(5), 0, current());
    assert_eq!(waiting.await.unwrap(), Some(at(5).root));
}

#[tokio::test]
async fn heights_below_the_floor_and_before_an_adoption_are_forgotten() {
    let settling = Settling::new(at(3), current());
    settling.applied(at(4), 4, current());
    assert_eq!(settling.at(3).await, None);
    settling.adopted(at(9), current());
    assert_eq!(settling.at(4).await, None);
    assert_eq!(settling.tip(), Some(at(9)));
}

#[tokio::test]
async fn a_height_waits_for_the_decisions_that_govern_it_never_for_its_parent() {
    let upgraded = Schedule::initial(Activation {
        version: CURRENT + 1,
        from: 9,
    });
    let settling = std::sync::Arc::new(Settling::new(at(2), current()));
    assert!(settling.form(4, 4).await.is_some());
    let waiting = tokio::spawn({
        let settling = settling.clone();
        async move { settling.form(9, 4).await }
    });
    tokio::task::yield_now().await;
    settling.applied(at(3), 0, current());
    assert!(settling.form(8, 4).await.is_some());
    assert!(!waiting.is_finished());
    settling.applied(at(7), 0, upgraded);
    assert!(waiting.await.unwrap().is_none());
    assert!(settling.form(8, 4).await.is_some());
}

#[tokio::test]
async fn a_network_created_at_the_oldest_version_proposes_on_both_sides_of_its_upgrade() {
    let created = Schedule::initial(Activation {
        version: OLDEST,
        from: 0,
    });
    let upgraded = Schedule::initial(Activation {
        version: CURRENT,
        from: 5,
    });
    let settling = Settling::new(at(2), created);
    assert!(settling.form(3, 4).await.is_some());
    assert!(settling.form(4, 4).await.is_some());
    settling.applied(at(3), 0, upgraded);
    assert!(settling.form(5, 4).await.is_some());
}

#[tokio::test]
async fn an_epoch_has_headed_blocks_once_their_version_runs_the_block_before_it() {
    let running = |version, from| {
        let version = version as u64;
        Schedule::initial(Activation { version, from })
    };
    for (founded_at, form) in [
        (Version::Closed, Form::Whole),
        (Version::Headed, Form::Headed),
    ] {
        let founded = Settling::new(at(0), running(founded_at, 0));
        assert_eq!(founded.form(1, 4).await, Some(form));
    }
    let settling = Settling::new(at(2), running(Version::Closed, 0));
    assert_eq!(settling.form(4, 4).await, Some(Form::Whole));
    settling.applied(at(7), 0, running(Version::Headed, 8));
    assert_eq!(settling.form(8, 4).await, Some(Form::Whole));
    assert_eq!(settling.form(12, 4).await, Some(Form::Headed));
    settling.applied(at(8), 0, running(Version::Headed, 7));
    assert_eq!(settling.form(8, 4).await, Some(Form::Headed));
}
