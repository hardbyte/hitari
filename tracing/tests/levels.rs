//! What an override does to a service, and what it can't do.

mod common;

use std::sync::atomic::Ordering::SeqCst;
use std::time::{Duration, Instant};

use common::{Control, Service, is_in_force, usual};
use hitari_tracing::Dial;
use serde_json::json;

#[test]
fn an_override_raises_the_level_and_ends_on_time_without_the_control_service() {
    let control = Control::start();
    control.change(json!({}), 7);
    let start = Instant::now();
    let service = Service::start(&control);
    assert!(service.dial.wait(Duration::from_secs(2)));
    assert_eq!(service.writes(), ["info", "debug", "prices"]);
    // It is confirmed soon, and not with the next question after 5 seconds.
    control.until(is_in_force);
    assert!(start.elapsed() < Duration::from_secs(2));
    let asked = control.asked.lock().unwrap().clone();
    assert_eq!(asked["service"], "the shop");
    assert_eq!(asked["namespace"], "default");
    assert!(!asked["instance"].as_str().unwrap().is_empty());

    control.down.store(true, SeqCst);
    while service.writes().len() > 1 {
        assert!(start.elapsed() < Duration::from_millis(7_500));
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(start.elapsed() > Duration::from_secs(5));
}

#[test]
fn an_override_names_modules_and_never_raises_protected_ones() {
    let control = Control::start();
    let dial = Dial::new("shop", usual()).with_never(["shop::cards", "aws"]);
    let service = Service::with(dial, &control);
    control.change(
        json!({"targets": ["shop", "h2", "aws"], "except": ["shop::prices"], "level": "trace"}),
        60,
    );
    let change = control.until(is_in_force);
    assert_eq!(change["problem"], "this service never raises aws");
    assert_eq!(service.writes(), ["info", "debug", "trace", "transport"]);
    tracing::debug!(target: "shop::cards", "card");
    assert_eq!(service.output.take(), Vec::<String>::new());

    // It ended early.
    *control.says.lock().unwrap() = json!([]);
    let start = Instant::now();
    while service.writes().len() > 1 {
        assert!(start.elapsed() < Duration::from_secs(7));
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A later control service can ask for something that narrows an override. Without it, too much
/// would be raised.
#[test]
fn an_override_with_an_unknown_field_is_not_followed_and_others_are() {
    let control = Control::start();
    let service = Service::start(&control);
    control.change(json!({"share": 0.1}), 60);
    let mut known = control.says.lock().unwrap()[0].clone();
    known.as_object_mut().unwrap().remove("share");
    known["name"] = json!("prices");
    known["targets"] = json!(["shop::prices"]);
    control
        .says
        .lock()
        .unwrap()
        .as_array_mut()
        .unwrap()
        .push(known);

    let change = control.until(is_in_force);
    assert_eq!(
        change["problem"],
        "this service's library is too old for share"
    );
    assert_eq!(service.writes(), ["info", "prices"]);
    let others = &control.asked.lock().unwrap()["overrides"][1];
    assert_eq!(others["name"], "prices");
    assert_eq!(others.get("problem"), None);
}

#[test]
fn libraries_that_would_use_up_the_limit_are_only_raised_by_name() {
    let control = Control::start();
    let service = Service::start(&control);
    control.change(json!({"level": "trace"}), 60);
    control.until(is_in_force);
    assert_eq!(service.writes(), ["info", "debug", "prices", "trace"]);

    control.change(json!({"targets": ["tokio::"], "level": "trace"}), 60);
    let start = Instant::now();
    while service.writes() != ["info", "runtime"] {
        assert!(start.elapsed() < Duration::from_secs(7));
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn request(customer: u64) {
    let span = tracing::info_span!(target: "shop", "request", customer.id = customer, route = "/");
    let _entered = span.enter();
    tracing::debug!(target: "shop", "wanted{customer}");
    let inner = tracing::debug_span!(target: "shop", "inner");
    // The work goes on elsewhere, as an async task does.
    let subscriber = tracing::dispatcher::get_default(Clone::clone);
    let work = move || {
        tracing::dispatcher::with_default(&subscriber, || {
            tracing::debug!(target: "shop", "outside{customer}");
            inner.in_scope(|| tracing::debug!(target: "shop", "inner{customer}"));
        });
    };
    std::thread::spawn(work).join().unwrap();
    tracing::info!(target: "shop", "usual{customer}");
}

#[test]
fn an_override_for_one_customer_is_chosen_in_the_service() {
    let control = Control::start();
    let service = Service::start(&control);
    control.change(json!({"attributes": {"customer.id": "42"}}), 60);
    assert_eq!(control.until(is_in_force).get("problem"), None);

    service.output.take();
    request(41);
    request(42);
    let expected = ["usual41", "wanted42", "inner42", "usual42"];
    assert_eq!(service.output.take(), expected);

    // An event's own field counts, and so does one that a span gets later.
    tracing::debug!(target: "shop", { customer.id = "42" }, "own");
    tracing::debug!(target: "shop", { customer.id = "41" }, "other");
    let span = tracing::info_span!(target: "shop", "late", customer.id = tracing::field::Empty);
    span.in_scope(|| {
        tracing::debug!(target: "shop", "early");
        span.record("customer.id", tracing::field::display(42));
        tracing::debug!(target: "shop", "late");
    });
    tracing::debug!(target: "shop", "after");
    assert_eq!(service.output.take(), ["own", "late"]);
    let change = control.until(|change| change["added"] == 4);
    assert_eq!(change["skipped"], 0);
}

#[test]
fn an_outer_span_can_get_its_attribute_inside_of_an_inner_one() {
    let control = Control::start();
    let service = Service::start(&control);
    control.change(json!({"attributes": {"customer.id": "42"}}), 60);
    control.until(is_in_force);
    service.output.take();

    // As when a handler with a span of its own finds out who is asking.
    let request =
        tracing::info_span!(target: "shop", "request", customer.id = tracing::field::Empty);
    let handler = request.in_scope(|| tracing::info_span!(target: "shop", "handler"));
    let poll = |work: &dyn Fn()| request.in_scope(|| handler.in_scope(work));
    poll(&|| {
        tracing::debug!(target: "shop", "before");
        request.record("customer.id", 42);
        tracing::debug!(target: "shop", "after");
    });
    poll(&|| {
        tracing::debug!(target: "shop", "later");
        let query = tracing::debug_span!(target: "shop", "query");
        let subscriber = tracing::dispatcher::get_default(Clone::clone);
        let work = move || {
            let _subscriber = tracing::dispatcher::set_default(&subscriber);
            query.in_scope(|| tracing::debug!(target: "shop", "elsewhere"));
        };
        std::thread::spawn(work).join().unwrap();
    });
    tracing::debug!(target: "shop", "outside");
    assert_eq!(service.output.take(), ["after", "later", "elsewhere"]);
}

#[test]
fn all_attributes_must_be_there_on_the_event_or_around_it() {
    let control = Control::start();
    let service = Service::start(&control);
    let attributes = json!({"customer.id": "42", "step": "pay"});
    control.change(json!({ "attributes": attributes }), 60);
    control.until(is_in_force);
    service.output.take();
    // A span that is usually too detailed is followed too.
    tracing::debug_span!(target: "quiet", "request", customer.id = %42).in_scope(|| {
        tracing::debug!(target: "shop", "one");
        tracing::debug!(target: "shop", step = "pay", "two");
        tracing::info_span!(target: "shop", "step", step = "pay")
            .in_scope(|| tracing::debug!(target: "shop", "three"));
    });
    tracing::debug!(target: "shop", step = "pay", "four");
    assert_eq!(service.output.take(), ["two", "three"]);
}

/// Other customers' events must not use up the limit.
#[test]
fn a_limit_holds_for_what_an_override_wants_and_never_for_the_usual() {
    let control = Control::start();
    let dial = Dial::new("shop", usual()).with_extra_per_second(10);
    let service = Service::with(dial, &control);
    control.change(json!({"attributes": {"customer.id": "42"}}), 60);
    control.until(is_in_force);
    service.output.take();
    for i in 0..5_000 {
        tracing::debug!(target: "shop", { customer.id = i % 1000 }, "wanted");
        if i % 10 == 0 {
            tracing::info!(target: "shop", "usual");
        }
    }
    let written = service.output.take();
    let count = |word: &str| written.iter().filter(|w| *w == word).count();
    assert_eq!((count("usual"), count("wanted")), (500, 5));

    let start = Instant::now();
    for _ in 0..500 {
        tracing::debug!(target: "shop", { customer.id = 42 }, "wanted");
    }
    let wanted = service.output.take().len();
    let seconds = start.elapsed().as_secs() as usize + 2;
    assert!((5..=10 * seconds).contains(&wanted), "{wanted}");
    let change = control.until(|change| change["skipped"] != 0);
    assert_eq!(change["added"], 5 + wanted);
    assert_eq!(change["skipped"], 500 - wanted);
}
