use super::*;

#[tokio::test]
async fn a_read_told_on_a_lane_is_received_whole() {
    let (mut far, mut near) = tokio::io::duplex(64);
    let fetched = Fetched {
        status: 206,
        content_type: Some("image/png".into()),
        total: Some(10),
        body: b"bytes".to_vec(),
        next: Some(5),
    };
    let telling = tokio::spawn({
        let fetched = fetched.clone();
        async move { told(&mut far, Ok(fetched)).await }
    });
    assert_eq!(received(&mut near, 5).await.unwrap(), fetched);
    telling.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_refusal_told_on_a_lane_is_received_as_one() {
    let (mut far, mut near) = tokio::io::duplex(64);
    let refusal = Refusal::new(reason::NOT_FOUND, "no node shares photos for reading");
    let telling = tokio::spawn({
        let refusal = refusal.clone();
        async move { told(&mut far, Err(refusal)).await }
    });
    assert_eq!(received(&mut near, 5).await.unwrap_err(), refusal);
    telling.await.unwrap().unwrap();
}

#[tokio::test]
async fn an_answer_past_the_asked_bytes_is_refused() {
    let (mut far, mut near) = tokio::io::duplex(64);
    let fetched = Fetched {
        status: 200,
        content_type: None,
        total: None,
        body: b"too many".to_vec(),
        next: None,
    };
    let telling = tokio::spawn(async move { told(&mut far, Ok(fetched)).await });
    let refusal = received(&mut near, 3).await.unwrap_err();
    assert_eq!(refusal.reason, reason::PROTOCOL);
    drop(near);
    let _ = telling.await.unwrap();
}
