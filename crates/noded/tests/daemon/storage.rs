use super::*;
use noded::wire::route;
use noded::wire::storage::{Ask, Page};

async fn read(http: &reqwest::Client, client: &Client, ask: &Ask) -> Page {
    let response = http
        .post(format!("{}{}", client.base(), route::STORAGE))
        .body(abi::encode(ask))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    abi::decode(&response.bytes().await.unwrap()).unwrap()
}

#[test]
fn actual_storage_route_pages_namespaces_and_counts_what_the_confirmed_view_holds() {
    apart!();
    let root = tempfile::tempdir().unwrap();
    let seat = Seat::new(root.path(), "n0");
    let founded = founding(root.path(), &[&seat], EPOCH_LENGTH);
    seat.init(&founded);
    let live = seat.start();
    let client = live.client.clone();
    client_runtime().block_on(async {
        let http = reqwest::Client::new();
        let totals = read(&http, &client, &Ask::default()).await;
        assert_eq!(
            totals.node_key,
            seat.identity.public_key().as_ref().to_vec()
        );
        assert!(totals.namespaces.total > host::RESERVED.len() as u64);
        assert!(totals.namespaces.rows.is_empty());
        assert_eq!(totals.namespaces.next, None);
        let names: Vec<&str> = totals
            .workspace
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert!(names.contains(&host::STATE_DIR));
        assert!(names.contains(&host::BLOBS_DIR));
        assert!(names.windows(2).all(|pair| pair[0] < pair[1]));
        let state = totals
            .workspace
            .iter()
            .find(|entry| entry.name == host::STATE_DIR)
            .unwrap();
        assert!(state.allocated_bytes.unwrap() > 0);
        if cfg!(unix) {
            let disk = totals.disk.as_ref().unwrap();
            assert!(disk.available_bytes <= disk.free_bytes);
            assert!(disk.free_bytes <= disk.total_bytes);
        }
        let mut after = None;
        let mut seen = Vec::new();
        loop {
            let page = read(
                &http,
                &client,
                &Ask {
                    namespace_after: after.clone(),
                    namespace_limit: 1,
                },
            )
            .await;
            assert!(page.namespaces.rows.len() <= 1);
            seen.extend(page.namespaces.rows);
            let Some(next) = page.namespaces.next else {
                break;
            };
            after = Some(next);
        }
        assert_eq!(seen.len() as u64, totals.namespaces.total);
        assert!(
            seen.windows(2)
                .all(|pair| pair[0].namespace < pair[1].namespace)
        );
        for reserved in host::RESERVED {
            let row = seen.iter().find(|row| row.namespace == reserved).unwrap();
            assert!(row.programs.is_empty());
        }
        let programmed = seen.iter().find(|row| !row.programs.is_empty()).unwrap();
        let program = programmed.programs[0].clone();
        let entries = client
            .state_entries(&program, Scan::range(Vec::new(), None))
            .await
            .unwrap();
        assert_eq!(programmed.keys, entries.len() as u64);
        let key_bytes: usize = entries.iter().map(|entry| entry.key.len()).sum();
        let value_bytes: usize = entries.iter().map(|entry| entry.value.len()).sum();
        assert_eq!(programmed.key_bytes, key_bytes as u64);
        assert_eq!(programmed.value_bytes, value_bytes as u64);
        let response = http
            .post(format!("{}{}", client.base(), route::STORAGE))
            .body(vec![255])
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
        let _: abi::Refusal = abi::decode(&response.bytes().await.unwrap()).unwrap();
        seat.admin(&client, Admin::Shutdown).await;
    });
    live.thread.join().unwrap();
}
