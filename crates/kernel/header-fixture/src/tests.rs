use tokio::runtime::Builder;
use tokio::task::coop;

use super::*;

#[test]
fn a_header_is_made_within_a_poll_that_used_up_its_turns() {
    let runtime = Builder::new_current_thread().build().unwrap();
    runtime.block_on(async {
        while coop::has_budget_remaining() {
            coop::consume_budget().await;
        }
        proved(Signed::by(1, &[1, 2, 3, 4]));
    });
}
