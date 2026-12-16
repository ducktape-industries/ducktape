use super::*;
use crate::founder_halo::{FounderHalo, answered};

#[tokio::test]
async fn only_a_confirmed_listing_releases_the_procedure_and_the_http_reader() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let home = workspace.founder_halo();
    std::fs::create_dir_all(home.keys_dir()).unwrap();
    std::fs::write(home.keys_dir().join("identity.key"), hex::encode([3; 32])).unwrap();
    let validator = PrivateKey::from_seed(1);
    let (listing, receiver) = watch::channel(FounderHalo::Unlisted);
    let opening = genesis_of(&workspace, &validator, receiver.clone());
    tokio::pin!(opening);
    assert!(futures::poll!(&mut opening).is_pending());
    let http = answered(receiver);
    tokio::pin!(http);
    assert!(futures::poll!(&mut http).is_pending());
    assert!(futures::poll!(&mut opening).is_pending());
    listing.send_replace(FounderHalo::Listed);
    let genesis = opening.await.unwrap();
    assert_eq!(genesis.node, validator.public_key().as_ref());
    assert_eq!(genesis.halo, home.identity().unwrap().public_key().as_ref());
    assert_eq!(http.await.0, StatusCode::OK);
    let resumed = genesis_of(&workspace, &validator, listing.subscribe()).await;
    assert_eq!(resumed.unwrap(), genesis);
}

#[tokio::test]
async fn failure_or_loss_of_the_companion_does_not_mint_another_recipient() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let validator = PrivateKey::from_seed(1);
    for failure in [
        Some(FounderHalo::Unkeyed),
        Some(FounderHalo::Stopped("bind failed".into())),
        Some(FounderHalo::Ended("lost".into())),
        None,
    ] {
        let (listing, receiver) = watch::channel(FounderHalo::Unlisted);
        let opening = genesis_of(&workspace, &validator, receiver.clone());
        tokio::pin!(opening);
        assert!(futures::poll!(&mut opening).is_pending());
        if let Some(state) = failure {
            listing.send_replace(state);
        }
        drop(listing);
        let Err(crate::Error::Setup(why)) = opening.await else {
            panic!("a failed registration must stop founding");
        };
        assert_eq!(
            answered(receiver).await,
            (StatusCode::SERVICE_UNAVAILABLE, why)
        );
        assert!(matches!(
            workspace.founder_halo().identity(),
            Err(node_home::Error::NoKey(_))
        ));
    }
}
