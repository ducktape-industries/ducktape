use axum::http::StatusCode;

use super::*;
use crate::node_halo::{Ending, NodeHalo, RUNS_NONE, answered};

#[tokio::test]
async fn only_a_confirmed_listing_releases_the_procedure_and_the_http_reader() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let home = workspace.halo();
    std::fs::create_dir_all(home.keys_dir()).unwrap();
    std::fs::write(home.keys_dir().join("identity.key"), hex::encode([3; 32])).unwrap();
    let validator = PrivateKey::from_seed(1);
    let (listing, receiver) = watch::channel(NodeHalo::Unlisted);
    let opening = genesis_of(&workspace, &validator, receiver.clone());
    tokio::pin!(opening);
    assert!(futures::poll!(&mut opening).is_pending());
    let http = answered(receiver);
    tokio::pin!(http);
    assert!(futures::poll!(&mut http).is_pending());
    assert!(futures::poll!(&mut opening).is_pending());
    let halo = home.identity().unwrap().public_key().as_ref().to_vec();
    listing.send_replace(NodeHalo::Listed { halo: halo.clone() });
    let genesis = opening.await.unwrap();
    assert_eq!(genesis.node, validator.public_key().as_ref());
    assert_eq!(genesis.halo, halo);
    let named = crate::wire::listed_as(&halo);
    assert_eq!(http.await, (StatusCode::OK, None, named));
    let resumed = genesis_of(&workspace, &validator, listing.subscribe()).await;
    assert_eq!(resumed.unwrap(), genesis);
}

#[tokio::test]
async fn failure_or_loss_of_the_node_halo_stops_founding_without_minting_a_recipient() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let validator = PrivateKey::from_seed(1);
    for failure in [
        Some(NodeHalo::Off),
        Some(NodeHalo::Unkeyed),
        Some(NodeHalo::Unowned),
        Some(NodeHalo::TakenOff),
        Some(NodeHalo::Stopped("bind failed".into())),
        Some(NodeHalo::Ended(Ending::Failed("lost".into()))),
        None,
    ] {
        let runs_none = matches!(
            failure,
            Some(NodeHalo::Off | NodeHalo::Unkeyed | NodeHalo::Unowned)
        );
        let set_so = runs_none.then_some(RUNS_NONE);
        let ends = matches!(failure, Some(NodeHalo::Ended(_)) | None);
        let (listing, receiver) = watch::channel(NodeHalo::Unlisted);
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
        let http = answered(receiver);
        tokio::pin!(http);
        let said = futures::poll!(&mut http);
        assert_eq!(
            said,
            match ends {
                true => std::task::Poll::Pending,
                false => {
                    std::task::Poll::Ready((StatusCode::SERVICE_UNAVAILABLE, set_so, why))
                }
            }
        );
        assert!(matches!(
            workspace.halo().identity(),
            Err(node_home::Error::NoKey(_))
        ));
    }
}
