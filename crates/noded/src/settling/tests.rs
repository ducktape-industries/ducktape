use node::Settled;

use super::Settling;

fn at(height: u64) -> Settled {
    Settled {
        height,
        root: [height as u8; 32],
    }
}

#[tokio::test]
async fn a_height_already_applied_answers_its_root_and_the_newest_is_the_tip() {
    let settling = Settling::new(at(3));
    settling.applied(at(4), 0);
    assert_eq!(settling.at(3).await, Some(at(3).root));
    assert_eq!(settling.tip(), Some(at(4)));
}

#[tokio::test]
async fn a_height_not_yet_applied_answers_once_the_writer_applies_it() {
    let settling = std::sync::Arc::new(Settling::new(at(3)));
    let waiting = tokio::spawn({
        let settling = settling.clone();
        async move { settling.at(5).await }
    });
    settling.applied(at(4), 0);
    settling.applied(at(5), 0);
    assert_eq!(waiting.await.unwrap(), Some(at(5).root));
}

#[tokio::test]
async fn heights_below_the_floor_and_before_an_adoption_are_forgotten() {
    let settling = Settling::new(at(3));
    settling.applied(at(4), 4);
    assert_eq!(settling.at(3).await, None);
    settling.adopted(at(9));
    assert_eq!(settling.at(4).await, None);
    assert_eq!(settling.tip(), Some(at(9)));
}
