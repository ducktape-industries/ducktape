use std::sync::atomic::{AtomicU64, Ordering};

use commonware_runtime::Runner as _;

use super::*;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

fn a_day_ahead(
    context: deterministic::Context,
) -> (Steady<deterministic::Context>, Arc<AtomicU64>) {
    let ahead = Arc::new(AtomicU64::new(DAY.as_millis() as u64));
    let (started, ticking) = (context.current(), context.child("elapsed"));
    let (told, walled) = (ahead.clone(), context.child("wall"));
    let steady = Steady::over(
        context,
        move || ticking.current().duration_since(started).unwrap(),
        move || walled.current() + Duration::from_millis(told.load(Ordering::Relaxed)),
    );
    (steady, ahead)
}

#[test]
fn a_deadline_ends_on_time_when_the_clock_is_set_back_before_it() {
    deterministic::Runner::timed(Duration::from_secs(60)).start(|context| async move {
        let (steady, ahead) = a_day_ahead(context.child("steady"));
        let started = context.current();
        let deadline = steady.current() + Duration::from_secs(2);
        steady.sleep(Duration::from_secs(1)).await;
        ahead.store(0, Ordering::Relaxed);
        steady.sleep_until(deadline).await;
        assert!(steady.current() >= deadline);
        let took = context.current().duration_since(started).unwrap();
        assert!(took < Duration::from_secs(3), "{took:?}");
    });
}

#[test]
fn a_date_follows_the_clock_wherever_it_is_set() {
    deterministic::Runner::default().start(|context| async move {
        let (steady, ahead) = a_day_ahead(context.child("steady"));
        assert_eq!(steady.date(), context.current() + DAY);
        ahead.store(0, Ordering::Relaxed);
        assert_eq!(steady.date(), context.current());
        assert_eq!(steady.child("next").date(), context.current());
    });
}

#[test]
fn the_runtimes_context_dates_by_the_computers_clock() {
    tokio::Runner::default().start(|context| async move {
        let before = SystemTime::now();
        let date = Steady::new(context).date();
        assert!((before..=SystemTime::now()).contains(&date));
    });
}
