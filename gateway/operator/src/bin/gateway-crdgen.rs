//! Prints the custom resource definitions, for the chart.

use hitari_operator::crd::{SamplingAllowance, SamplingBoost, SamplingGateway, SamplingPolicy};
use kube::CustomResourceExt;
use serde_json::Value;

fn main() {
    let definitions = [
        SamplingGateway::crd(),
        SamplingPolicy::crd(),
        SamplingAllowance::crd(),
        SamplingBoost::crd(),
    ];
    for definition in definitions {
        let mut definition = serde_json::to_value(definition).unwrap();
        remove_formats(&mut definition);
        // JSON is also YAML.
        println!("---\n{definition:#}");
    }
}

/// Kubernetes warns about the formats of unsigned numbers, which it doesn't know.
fn remove_formats(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|key, value| {
                key != "format" || !value.as_str().is_some_and(|v| v.starts_with("uint"))
            });
            fields.values_mut().for_each(remove_formats);
        }
        Value::Array(values) => values.iter_mut().for_each(remove_formats),
        _ => {}
    }
}
