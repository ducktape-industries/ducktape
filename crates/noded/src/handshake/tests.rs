use std::sync::atomic::{AtomicU64, Ordering};

use commonware_cryptography::Signer as _;
use commonware_runtime::{Runner as _, Supervisor as _, deterministic, mocks};
use commonware_stream::Upgrader as _;
use node::Steady;

use super::*;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// A node started on a clock a day ahead, and by how many seconds it is now.
pub(crate) fn started_a_day_ahead(
    context: &deterministic::Context,
) -> (Steady<deterministic::Context>, Arc<AtomicU64>) {
    let ahead = Arc::new(AtomicU64::new(DAY.as_secs()));
    let (ticking, telling) = (context.child("ticking"), context.child("telling"));
    let (began, told) = (context.current(), ahead.clone());
    let steady = Steady::over(
        context.child("steady"),
        move || ticking.current().duration_since(began).unwrap(),
        move || telling.current() + Duration::from_secs(told.load(Ordering::Relaxed)),
    );
    (steady, ahead)
}

fn older(signer: PrivateKey, dates: impl Dates + Send + Sync + 'static) -> Upgrade {
    let (ahead, age) = (Duration::from_secs(5), Duration::from_secs(10));
    dated(signer, dates, ahead, age)
}

async fn links(
    context: &deterministic::Context,
    node: &Steady<deterministic::Context>,
    listening: impl FnOnce(PrivateKey, deterministic::Context) -> Upgrade,
) -> bool {
    let (dialer, listener) = (PrivateKey::from_seed(1), PrivateKey::from_seed(2));
    let (dialed, dialing) = (listener.public_key(), dialer.public_key());
    let (to_listener, from_dialer) = mocks::Channel::init();
    let (to_dialer, from_listener) = mocks::Channel::init();
    let dial = upgrade(dialer, node.child("dates")).dial(
        node.child("dial"),
        b"mesh",
        1024,
        dialed,
        from_listener,
        to_listener,
    );
    let listen = listening(listener, context.child("dates")).listen(
        context.child("listen"),
        b"mesh",
        1024,
        |_| async { true },
        from_dialer,
        to_dialer,
    );
    let (dialed, listened) = futures::join!(dial, listen);
    dialed.is_ok() && listened.is_ok_and(|linked| linked.0 == dialing)
}

#[test]
fn a_node_whose_clock_is_a_day_off_links_to_the_others() {
    deterministic::Runner::default().start(|context| async move {
        let (node, _) = started_a_day_ahead(&context);
        assert!(links(&context, &node, upgrade).await);
    });
}

#[test]
fn an_older_node_takes_the_date_of_a_node_whose_clock_was_set_back_by_a_day_since_it_started() {
    deterministic::Runner::default().start(|context| async move {
        let (node, ahead) = started_a_day_ahead(&context);
        let refused = !links(&context, &node, older).await;
        assert!(refused, "an older node refuses a date a day off");
        ahead.store(0, Ordering::Relaxed);
        assert_eq!(node.current(), context.current() + DAY);
        assert!(links(&context, &node, older).await);
    });
}
