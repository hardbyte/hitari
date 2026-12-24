//! `docs/resources.md` is written by hand, so this checks that it has every field.

use hitari_control::crd::{TelemetryOverride, TelemetryOverridePolicy};
use kube::CustomResourceExt;
use serde_json::Value;

/// The names of all fields in a schema, also of those inside others.
fn fields(schema: &Value, found: &mut Vec<String>) {
    if let Some(properties) = schema["properties"].as_object() {
        for (name, schema) in properties {
            found.push(name.clone());
            fields(schema, found);
        }
    }
    if schema["items"].is_object() {
        fields(&schema["items"], found);
    }
}

#[test]
fn the_documentation_has_every_field() {
    let page = concat!(env!("CARGO_MANIFEST_DIR"), "/../docs/resources.md");
    let page = std::fs::read_to_string(page).unwrap();
    let (first, second) = page.split_once("\n## TelemetryOverridePolicy").unwrap();
    for (text, resource) in [
        (first, TelemetryOverride::crd()),
        (second, TelemetryOverridePolicy::crd()),
    ] {
        let resource = serde_json::to_value(resource).unwrap();
        let schema = &resource["spec"]["versions"][0]["schema"]["openAPIV3Schema"];
        let mut found = Vec::new();
        for part in ["spec", "status"] {
            fields(&schema["properties"][part], &mut found);
        }
        assert!(found.len() > 5, "no fields in {schema}");
        // A field inside another is written as `outer.inner`.
        let is_missing = |name: &String| {
            ![
                format!("`{name}`"),
                format!(".{name}`"),
                format!("`{name}."),
            ]
            .iter()
            .any(|written| text.contains(written))
        };
        found.retain(is_missing);
        assert!(found.is_empty(), "docs/resources.md lacks {found:?}");
    }
}
