use super::*;

#[tokio::test]
async fn asks_the_node_for_one_page_and_returns_only_the_public_description() {
    let ask = wire::CatalogAsk {
        after: Some("before".into()),
        limit: MAX_PAGE + 1,
    };
    let result = read(&abi::encode(&ask), async |asked| {
        assert_eq!(asked.after, ask.after);
        assert_eq!(asked.limit, MAX_PAGE);
        Ok(wire::CatalogPage {
            offered: vec![wire::Offered {
                id: "editor".into(),
                title: "Editor".into(),
                summary: "Write together".into(),
                needs: vec!["text".into()],
                roles: vec![],
                view: false,
                founded: false,
                required: false,
                needed_by: vec![],
                code: abi::BlobId::Sha256([1; 32]),
                code_len: 123,
                params: vec![9],
            }],
            next: Some("editor".into()),
        })
    })
    .await
    .unwrap();
    let page: CatalogPage = abi::decode(&result).unwrap();
    assert_eq!(page.next.as_deref(), Some("editor"));
    assert_eq!(
        page.offered,
        [CatalogEntry {
            id: "editor".into(),
            title: "Editor".into(),
            summary: "Write together".into(),
            needs: vec!["text".into()],
        }]
    );
}

#[tokio::test]
async fn malformed_or_empty_asks_do_not_fetch_and_a_stale_cursor_is_not_an_empty_page() {
    let ask = CatalogAsk {
        after: None,
        limit: 0,
    };
    for bad in [abi::encode(&ask), vec![]] {
        assert!(read(&bad, async |_| unreachable!()).await.is_err());
    }
    let ask = CatalogAsk {
        after: Some("gone".into()),
        limit: 1,
    };
    let stale = Refusal::new(reason::STALE, "gone");
    let result = read(&abi::encode(&ask), async |_| {
        Err(node_client::Error::Refused(stale.clone()))
    })
    .await;
    assert_eq!(result, Err(stale));
}
