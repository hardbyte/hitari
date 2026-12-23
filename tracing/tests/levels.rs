//! What an override does to a service, and what it can't do.

mod common;

use std::sync::atomic::Ordering::SeqCst;
use std::time::{Duration, Instant};

use common::{Control, Service, is, is_in_force, levels, usual};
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
    assert_eq!(asked["usualLogs"], "quiet=warn,info");
    assert_eq!(asked.get("usualTraces"), None);
    assert!(!asked["instance"].as_str().unwrap().is_empty());

    control.down.store(true, SeqCst);
    while service.writes().len() > 1 {
        assert!(start.elapsed() < Duration::from_millis(7_500));
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(start.elapsed() > Duration::from_secs(5));
}

#[test]
fn an_override_names_modules_and_never_changes_protected_ones() {
    let control = Control::start();
    let dial = Dial::new("shop", usual()).with_never(["shop::cards", "aws"]);
    let service = Service::with(dial, &control);
    control.change(
        json!({"logs": levels("shop=trace,h2=trace,aws=trace"), "except": ["shop::prices"]}),
        60,
    );
    let change = control.until(is_in_force);
    assert_eq!(change["problem"], json!({"cause": "never", "about": "aws"}));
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
/// would change.
#[test]
fn an_override_that_the_library_does_not_know_is_not_followed_and_others_are() {
    let control = Control::start();
    let service = Service::start(&control);
    control.change(json!({"logs": levels("shop::prices=debug")}), 60);
    let known = control.says.lock().unwrap()[0].clone();
    for (more, problem) in [
        (json!({"share": 0.1}), "share"),
        (json!({"when": {"between": [1, 2]}}), "when"),
        (json!({"logs": levels("loud")}), "logs"),
    ] {
        control.change(more, 60);
        let mut prices = known.clone();
        prices["name"] = json!("prices");
        control
            .says
            .lock()
            .unwrap()
            .as_array_mut()
            .unwrap()
            .push(prices);
        let change = control.until(|change| {
            is_in_force(change) && change["problem"] == json!({"cause": "tooOld", "about": problem})
        });
        assert_eq!(change["isRefused"], true);
        assert_eq!(service.writes(), ["info", "prices"]);
        let others = &control.asked.lock().unwrap()["overrides"][1];
        assert_eq!(others["uid"], "prices");
        assert_eq!(others.get("problem"), None);
        assert_eq!(others.get("isRefused"), None);
    }
}

#[test]
fn libraries_that_would_use_up_the_limit_are_only_raised_by_name() {
    let control = Control::start();
    let service = Service::start(&control);
    control.change(json!({"logs": levels("trace")}), 60);
    control.until(is_in_force);
    assert_eq!(service.writes(), ["info", "debug", "prices", "trace"]);

    control.change(json!({"logs": levels("tokio::=trace")}), 60);
    service.until_it_writes(&["info", "runtime"]);

    // A condition names one too.
    let named = json!({"target": {"is": "startsWith", "value": "h2"}});
    control.change(json!({ "when": named }), 60);
    service.until_it_writes(&["info", "transport"]);
}

#[test]
fn an_override_can_lower_the_level_and_ends_on_time_without_the_control_service() {
    let control = Control::start();
    control.change(json!({"logs": levels("shop=warn,shop::prices=debug")}), 6);
    let service = Service::start(&control);
    assert!(service.dial.wait(Duration::from_secs(2)));
    let start = Instant::now();
    assert_eq!(service.writes(), ["prices"]);
    tracing::warn!(target: "shop", "warning");
    tracing::info!(target: "stock", "elsewhere");
    assert_eq!(service.output.take(), ["warning", "elsewhere"]);
    let change = control.until(|change| change["logsRemoved"] == 1);
    assert_eq!(change["logsAdded"], 1);

    control.down.store(true, SeqCst);
    service.until_it_writes(&["info"]);
    assert!(start.elapsed() > Duration::from_secs(4));
}

/// Nobody's search is hidden by someone else.
#[test]
fn of_several_overrides_the_most_detail_wins() {
    let control = Control::start();
    let service = Service::start(&control);
    control.change(json!({"logs": levels("off")}), 60);
    let mut loud = control.says.lock().unwrap()[0].clone();
    loud["name"] = json!("other");
    loud["logs"] = levels("debug");
    loud["when"] = is("customer.id", 42);
    control
        .says
        .lock()
        .unwrap()
        .as_array_mut()
        .unwrap()
        .push(loud);
    control.until(is_in_force);
    service.output.take();
    request(41);
    request(42);
    let expected = ["wanted42", "inner42", "usual42"];
    assert_eq!(service.output.take(), expected);
}

#[test]
fn conditions_are_joined_with_and_or_and_not() {
    let control = Control::start();
    let service = Service::start(&control);
    let has = |name: &str| json!({"attribute": {"name": name, "is": "present"}});
    let slow = json!({"attribute": {"name": "took", "is": "greater", "value": 500}});
    let prices = json!({"target": {"is": "startsWith", "value": "shop::prices"}});
    let when = json!({"any": [
        {"all": [is("region", "eu"), {"not": has("cached")}]},
        {"all": [prices, slow]},
    ]});
    control.change(json!({ "when": when }), 60);
    control.until(is_in_force);
    service.output.take();
    tracing::info_span!(target: "shop", "request", region = "eu").in_scope(|| {
        tracing::debug!(target: "shop", "one");
        tracing::debug!(target: "shop", cached = true, "two");
        tracing::info_span!(target: "shop", "cache", cached = tracing::field::Empty).in_scope(
            || {
                tracing::debug!(target: "shop", "three");
                tracing::Span::current().record("cached", true);
                tracing::debug!(target: "shop", "four");
            },
        );
    });
    tracing::debug!(target: "shop::prices", took = 501.5, "five");
    tracing::debug!(target: "shop::prices", took = 499, "six");
    tracing::debug!(target: "shop", took = 501, "seven");
    assert_eq!(service.output.take(), ["one", "three", "five"]);
}

/// They say where the records of others belong.
#[test]
fn lowering_logs_keeps_the_usual_spans() {
    let control = Control::start();
    let service = Service::start(&control);
    control.change(json!({"logs": levels("off")}), 60);
    control.until(is_in_force);
    let span = tracing::info_span!(target: "shop", "request");
    assert!(!span.is_disabled());
    span.in_scope(|| assert!(!tracing::Span::current().is_none()));
    assert_eq!(service.writes(), Vec::<String>::new());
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
    control.change(json!({"when": is("customer.id", "42")}), 60);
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
    let change = control.until(|change| change["logsAdded"] == 4);
    assert_eq!(change["skipped"], 0);
}

/// It is cut to a week, and must not overflow.
#[test]
fn an_end_can_be_too_far_away() {
    let control = Control::start();
    let service = Service::start(&control);
    control.change(json!({}), u64::MAX);
    control.until(is_in_force);
    assert_eq!(service.writes().len(), 3);
}

/// What was found on a span is about the tests of the override that it was found for.
#[test]
fn an_override_that_takes_the_name_of_an_older_one_starts_afresh() {
    let control = Control::start();
    let service = Service::start(&control);
    let customer = |id: &str| json!({"when": is("customer.id", id)});
    control.change(customer("42"), 60);
    control.until(is_in_force);
    let _request = tracing::info_span!("request", customer.id = 42).entered();
    service.output.take();
    tracing::debug!("detail");
    assert_eq!(service.output.take(), ["detail"]);
    control.until(|change| change["logsAdded"] == 1);

    control.change(customer("43"), 60);
    control.until(|change| change["logsAdded"] == 0);
    service.output.take();
    tracing::debug!("detail");
    assert_eq!(service.output.take(), Vec::<String>::new());
}

#[test]
fn an_outer_span_can_get_its_attribute_inside_of_an_inner_one() {
    let control = Control::start();
    let service = Service::start(&control);
    control.change(json!({"when": is("customer.id", "42")}), 60);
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
    let both = json!({"all": [is("customer.id", "42"), is("step", "pay")]});
    control.change(json!({ "when": both }), 60);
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
    control.change(json!({"when": is("customer.id", "42")}), 60);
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
    assert_eq!(change["logsAdded"], 5 + wanted);
    assert_eq!(change["skipped"], 500 - wanted);
}

/// Whoever asked must not take the usual traces for more detailed ones.
#[test]
fn a_service_without_an_output_for_it_says_so() {
    let control = Control::start();
    let service = Service::start(&control);
    control.change(json!({"traces": levels("debug")}), 60);
    let problem = json!({"cause": "noTraces"});
    let change = control.until(|change| change["problem"] == problem);
    assert_eq!(change.get("isRefused"), None);
    assert_eq!(service.writes(), ["info", "debug", "prices"]);

    control.change(json!({"logs": null, "traces": levels("debug")}), 60);
    let change = control.until(|change| change["isRefused"] == true);
    assert_eq!(change["problem"], problem);
    assert_eq!(service.writes(), ["info"]);
}
