use tokio::sync::Mutex;

use super::*;

#[tokio::test]
async fn an_ask_in_flight_lets_go_of_what_the_run_waits_for() {
    let connection = Mutex::new(());
    let (open, opened) = tokio::sync::oneshot::channel();
    let mut flying = Flying::new();
    flying.push(async {
        let _opening = connection.lock().await;
        opened.await
    });
    assert!(futures::poll!(pin!(flying.next())).is_pending());
    open.send("opened").unwrap();
    drop(flying.beside(connection.lock()).await);
    assert_eq!(flying.next().await, Some(Ok("opened")));
    assert_eq!(flying.next().await, None);
}

#[tokio::test]
async fn what_is_answered_while_the_run_waits_is_handed_to_it_next_in_the_order_it_came() {
    let mut asked = Vec::new();
    let mut flying = Flying::new();
    for _ in 0..3 {
        let (answer, answered) = tokio::sync::oneshot::channel();
        asked.push(answer);
        flying.push(answered);
    }
    let (last, second) = (asked.pop().unwrap(), asked.pop().unwrap());
    let (done, waited) = tokio::sync::oneshot::channel();
    let mut waiting = Box::pin(flying.beside(waited));
    for (answer, says) in [(last, 3), (second, 2)] {
        answer.send(says).unwrap();
        assert!(futures::poll!(&mut waiting).is_pending());
    }
    done.send(()).unwrap();
    waiting.await.unwrap();
    assert_eq!(flying.next().await, Some(Ok(3)));
    assert_eq!(flying.next().await, Some(Ok(2)));
    asked.pop().unwrap().send(1).unwrap();
    assert_eq!(flying.next().await, Some(Ok(1)));
    assert_eq!(flying.next().await, None);
}
