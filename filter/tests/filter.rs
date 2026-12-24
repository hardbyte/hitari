use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use hitari_filter::Filter;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{
    AnyValue, InstrumentationScope, KeyValue, any_value::Value,
};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Span};

type Attributes<'a> = &'a [(&'a str, &'a str)];

fn attributes(all: Attributes<'_>) -> Vec<KeyValue> {
    let one = |(key, value): &(&str, &str)| KeyValue {
        key: (*key).into(),
        value: Some(AnyValue {
            value: Some(Value::StringValue((*value).into())),
        }),
        ..Default::default()
    };
    all.iter().map(one).collect()
}

fn resource(more: Attributes<'_>) -> Option<Resource> {
    let mut all = attributes(&[("service.name", "shop"), ("k8s.namespace.name", "a")]);
    all.extend(attributes(more));
    Some(Resource {
        attributes: all,
        ..Default::default()
    })
}

fn scope(name: &str) -> Option<InstrumentationScope> {
    Some(InstrumentationScope {
        name: name.into(),
        ..Default::default()
    })
}

/// The severities that are left of a trace, debug, info, warn and error record, and of one without.
fn logs(filter: &Filter, from: Attributes<'_>, target: &str, own: Attributes<'_>) -> Vec<i32> {
    let records = [1, 5, 9, 13, 17, 0].map(|severity_number| LogRecord {
        severity_number,
        attributes: attributes(own),
        ..Default::default()
    });
    let mut request = ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            resource: resource(from),
            scope_logs: vec![ScopeLogs {
                scope: scope(target),
                log_records: records.into(),
                ..Default::default()
            }],
            ..Default::default()
        }],
    };
    filter.logs(&mut request);
    let scopes = request.resource_logs.iter().flat_map(|r| &r.scope_logs);
    let records = scopes.flat_map(|s| &s.log_records);
    records.map(|record| record.severity_number).collect()
}

fn spans(filter: &Filter, own: Attributes<'_>) -> usize {
    let mut request = ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: resource(&[]),
            scope_spans: vec![ScopeSpans {
                scope: scope("shop"),
                spans: vec![Span {
                    attributes: attributes(own),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }],
    };
    filter.spans(&mut request);
    request.resource_spans.len()
}

/// Answers every question with `overrides`. Returns where to ask.
fn control(overrides: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut question = [0; 4096];
            let _ = stream.read(&mut question).unwrap();
            let answer = format!(r#"{{"askEvery": 1, "overrides": [{overrides}]}}"#);
            let length = answer.len();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{answer}"
            )
            .unwrap();
        }
    });
    url
}

#[test]
fn only_the_usual_levels_go_on() {
    let filter = Filter::new(None, "filter".into(), "info,sqlx=warn".parse().unwrap());
    // What has no severity can't be judged.
    assert_eq!(logs(&filter, &[], "shop::prices", &[]), [9, 13, 17, 0]);
    assert_eq!(logs(&filter, &[], "sqlx::query", &[]), [13, 17, 0]);
    let own = [("hitari.usual_logs", "error,shop=debug")];
    assert_eq!(logs(&filter, &own, "shop", &[]), [5, 9, 13, 17, 0]);
    assert_eq!(logs(&filter, &own, "sqlx", &[]), [17, 0]);
    // The usual spans, and those of who doesn't say.
    assert_eq!(spans(&filter, &[("level", "INFO")]), 1);
    assert_eq!(spans(&filter, &[]), 1);
    assert_eq!(spans(&filter, &[("level", "DEBUG")]), 0);
    assert_eq!(spans(&filter, &[("target", "sqlx")]), 0);
}

#[test]
fn an_override_is_followed_where_its_attributes_are_on_the_record() {
    let url = control(
        r#"{"name": "x", "uid": "x", "endsIn": 60, "except": [],
        "logs": [{"target": "shop", "level": "debug"}],
        "when": {"attribute": {"name": "customer.id", "is": "equal", "value": "42"}}}"#,
    );
    let filter = Filter::new(Some(url), "filter".into(), "info".parse().unwrap());
    let customer = [("customer.id", "42")];
    let start = Instant::now();
    while logs(&filter, &[], "shop", &customer) != [5, 9, 13, 17, 0] {
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(logs(&filter, &[], "sqlx", &customer), [9, 13, 17, 0]);
    assert_eq!(
        logs(&filter, &[], "shop", &[("customer.id", "1")]),
        [9, 13, 17, 0]
    );
    assert_eq!(logs(&filter, &[], "shop", &[]), [9, 13, 17, 0]);
    // It asks for nothing in traces.
    assert_eq!(
        spans(&filter, &[("level", "DEBUG"), ("customer.id", "42")]),
        0
    );
}
