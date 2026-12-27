//! In a process of its own, because the `log` crate has one logger and level for all threads.

mod common;

use std::sync::atomic::Ordering::SeqCst;
use std::time::Duration;

use common::{Control, Service};
use hitari_tracing::Dial;

#[test]
fn questions_to_the_control_service_leave_nothing_in_a_service_that_logs_everything() {
    let control = Control::start();
    control.ask_every.store(1, SeqCst);
    let everything = "trace".parse().unwrap();
    let service = Service::global_dial(Dial::new("shop", everything), &control);
    assert!(service.dial.wait(Duration::from_secs(5)));
    std::thread::sleep(Duration::from_millis(1500));
    assert!(service.output.take().is_empty());

    // The service's own use of the same library still shows, and so does what the dial has to say.
    log::debug!(target: "ureq::run", "mine");
    assert_eq!(service.output.take(), ["mine"]);
    control.down.store(true, SeqCst);
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(service.output.take(), ["Can't"]);
}
