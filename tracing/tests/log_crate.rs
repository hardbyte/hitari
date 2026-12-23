//! In a process of its own, because the `log` crate has one logger and level for all threads.

mod common;

use common::{Control, Service, is_in_force};
use serde_json::json;

/// `tracing-subscriber` passes these on, for programs that still use the `log` crate.
#[test]
fn records_of_the_log_crate_are_raised_by_their_own_target() {
    let control = Control::start();
    let service = Service::global(&control);
    service.output.take();
    log::warn!(target: "quiet", "warning");
    log::info!(target: "quiet", "quiet");
    log::debug!(target: "old", "before");
    assert_eq!(service.output.take(), ["warning"]);
    control.change(json!({"targets": ["old"]}), 60);
    control.until(is_in_force);
    service.output.take();
    log::debug!(target: "old", "raised");
    log::debug!(target: "other", "other");
    assert_eq!(service.output.take(), ["raised"]);
}
