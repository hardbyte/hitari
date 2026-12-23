//! In a process of its own, because the library logs to the subscriber of the whole process.

mod common;

use common::{Control, Fails, Service, is_in_force};
use serde_json::json;

/// What the library logs goes through the service's own layers.
#[test]
fn overrides_start_and_end_even_when_a_layer_panics() {
    let control = Control::start();
    let service = Service::global_with(&control, Some(Fails));
    for _ in 0..2 {
        control.change(json!({}), 3);
        control.until(is_in_force);
        service.until_it_writes(&["info", "debug", "prices"]);
        service.until_it_writes(&["info"]);
    }
}
