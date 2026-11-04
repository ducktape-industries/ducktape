use super::*;

fn answer(status: u16, headers: &[(&str, &str)], body: &'static [u8]) -> reqwest::Response {
    let mut built = axum::http::Response::builder().status(status);
    for (name, value) in headers {
        built = built.header(*name, *value);
    }
    reqwest::Response::from(built.body(body.to_vec()).unwrap())
}

#[tokio::test]
async fn a_service_that_ignores_the_range_is_cut_to_it() {
    let answered = answer(200, &[("content-type", "text/plain")], b"abcdefgh");
    let fetched = taken(answered, 2, 3).await.unwrap();
    assert_eq!(fetched.status, 200);
    assert_eq!(fetched.content_type.as_deref(), Some("text/plain"));
    assert_eq!(
        (fetched.body.as_slice(), fetched.total, fetched.next),
        (&b"cde"[..], Some(8), Some(5))
    );
}

#[tokio::test]
async fn a_ranged_answer_reads_its_total_from_the_content_range() {
    let answered = answer(206, &[("content-range", "bytes 5-7/8")], b"fgh");
    let fetched = taken(answered, 5, 3).await.unwrap();
    assert_eq!(fetched.status, 206);
    assert_eq!(
        (fetched.body.as_slice(), fetched.total, fetched.next),
        (&b"fgh"[..], Some(8), None)
    );
}

#[test]
fn kept_skips_across_chunks_and_stops_at_its_limit() {
    let mut kept = Kept::new(3, 4);
    assert_eq!(kept.take(b"ab"), Taking::Room);
    assert_eq!(kept.take(b"cde"), Taking::Room);
    assert_eq!(kept.take(b"fgh"), Taking::Full);
    let fetched = kept.fetched(200, None, None, 3);
    assert_eq!(
        (fetched.body.as_slice(), fetched.next),
        (&b"defg"[..], Some(7))
    );
}

#[test]
fn an_answer_that_fills_the_read_exactly_has_no_next() {
    let mut kept = Kept::new(0, 3);
    assert_eq!(kept.take(b"abc"), Taking::Room);
    let fetched = kept.fetched(200, None, None, 0);
    assert_eq!(fetched.next, None);
}

#[tokio::test]
async fn a_range_of_an_unknown_total_that_fills_the_read_has_a_next() {
    let answered = answer(206, &[("content-range", "bytes 0-2/*")], b"abc");
    let fetched = taken(answered, 0, 3).await.unwrap();
    assert_eq!((fetched.total, fetched.next), (None, Some(3)));
    let short = answer(206, &[("content-range", "bytes 0-1/*")], b"ab");
    let fetched = taken(short, 0, 3).await.unwrap();
    assert_eq!(fetched.next, None);
}
