//! Which layer each package of this repository is in, and whether they keep to it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{fs, io};

use serde::Deserialize;

pub struct Layer {
    pub name: &'static str,
    pub what: &'static str,
    pub packages: &'static [&'static str],
}

/// From the top. A package may only depend on packages in the layers below its own.
pub const LAYERS: &[Layer] = &[
    Layer {
        name: "Checks",
        what: "This check. It is at the top, so that nothing can need it.",
        packages: &["hitari-layers"],
    },
    Layer {
        name: "Gateway programs",
        what: "What runs the gateway. Paused, like the gateway.",
        packages: &["arrow-engine", "hitari-operator"],
    },
    Layer {
        name: "Gateway",
        what: "The tail sampling experiment. It is above the product, so that the product can't need it.",
        packages: &["hitari-gateway"],
    },
    Layer {
        name: "Demo",
        what: "Services to try Hītari on.",
        packages: &["hitari-demo"],
    },
    Layer {
        name: "Grafana",
        what: "What the Grafana plugin runs in the browser. Its other parts are not in Rust.",
        packages: &["hitari-preview"],
    },
    Layer {
        name: "Control",
        what: "The control service, `kubectl hitari` and its page.",
        packages: &["hitari-control"],
    },
    Layer {
        name: "Libraries",
        what: "What a service adds, one for each language. They must stay small, so they can't need the control service.",
        packages: &["hitari-python", "hitari-tracing"],
    },
    Layer {
        name: "Core",
        what: "What the libraries share.",
        packages: &["hitari-core"],
    },
];

/// Each package, with those of this repository that it depends on.
pub type Graph = BTreeMap<String, BTreeSet<String>>;

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    manifest_path: PathBuf,
    dependencies: Vec<Dependency>,
}

#[derive(Deserialize)]
struct Dependency {
    /// The package's own name, also when the manifest renames it.
    name: String,
}

pub fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
}

/// Reads the manifests, not the workspace's list of members, as some packages are outside it.
/// Dependencies for tests and builds, and optional ones, count too.
pub fn read(root: &Path) -> Graph {
    let mut manifests = Vec::new();
    find_manifests(root, &mut manifests).expect("can't look for manifests");
    let mut packages = BTreeMap::new();
    for manifest in manifests {
        if packages.contains_key(&manifest) {
            continue;
        }
        for package in metadata(&manifest).packages {
            packages.insert(package.manifest_path.clone(), package);
        }
    }
    let names: BTreeSet<_> = packages.values().map(|p| p.name.clone()).collect();
    assert_eq!(
        names.len(),
        packages.len(),
        "two packages have the same name"
    );
    let ours = |package: Package| {
        let needs = package.dependencies.into_iter().map(|d| d.name);
        (package.name, needs.filter(|n| names.contains(n)).collect())
    };
    packages.into_values().map(ours).collect()
}

fn find_manifests(dir: &Path, found: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if entry.file_type()?.is_dir() {
            if name != "target"
                && name != "node_modules"
                && !name.to_string_lossy().starts_with('.')
            {
                find_manifests(&entry.path(), found)?;
            }
        } else if name == "Cargo.toml" {
            found.push(entry.path());
        }
    }
    Ok(())
}

fn metadata(manifest: &Path) -> Metadata {
    let cargo = std::env::var_os("CARGO").unwrap_or("cargo".into());
    let output = Command::new(cargo)
        .args([
            "metadata",
            "--no-deps",
            "--format-version=1",
            "--manifest-path",
        ])
        .arg(manifest)
        .output()
        .expect("can't run cargo");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{}: {error}", manifest.display());
    serde_json::from_slice(&output.stdout).expect("cargo metadata has another format")
}

/// What is wrong, one line for each. Empty when all is well.
pub fn problems(layers: &[Layer], graph: &Graph) -> Vec<String> {
    let mut problems = Vec::new();
    let mut places = BTreeMap::new();
    for (depth, layer) in layers.iter().enumerate() {
        for &package in layer.packages {
            if !graph.contains_key(package) {
                problems.push(format!("{package} is in {}, but doesn't exist", layer.name));
            }
            if let Some((_, other)) = places.insert(package, (depth, layer.name)) {
                problems.push(format!("{package} is in both {other} and {}", layer.name));
            }
        }
    }
    for (package, needs) in graph {
        let Some((depth, layer)) = places.get(package.as_str()) else {
            problems.push(format!("{package} is in no layer"));
            continue;
        };
        for need in needs {
            if let Some((below, other)) = places.get(need.as_str())
                && below <= depth
            {
                problems.push(format!(
                    "{package} ({layer}) depends on {need} ({other}), which is not in a layer below"
                ));
            }
        }
    }
    problems
}

/// The text of `LAYERS.md`.
pub fn page(layers: &[Layer], graph: &Graph) -> String {
    let mut page = String::from(
        "<!-- Written by `cargo run -p hitari-layers --example graph`. Change `layers/src/lib.rs` instead. -->

# Layers

Each package is in one layer, and depends only on packages in the layers below. An arrow goes from
a package to one that it depends on.

```mermaid
flowchart TB
",
    );
    for (depth, layer) in layers.iter().enumerate() {
        writeln!(page, "    subgraph layer{depth}[\"{}\"]", layer.name).unwrap();
        for package in layer.packages {
            writeln!(page, "        {package}").unwrap();
        }
        page.push_str("    end\n");
    }
    // Invisible links, which keep the layers in order where no package depends on the next one.
    for depth in 1..layers.len() {
        writeln!(page, "    layer{} ~~~ layer{depth}", depth - 1).unwrap();
    }
    for (package, needs) in graph {
        for need in needs {
            writeln!(page, "    {package} --> {need}").unwrap();
        }
    }
    page.push_str("```\n\n| Layer | Packages | What it is |\n| --- | --- | --- |\n");
    for layer in layers {
        let packages: Vec<_> = layer.packages.iter().map(|p| format!("`{p}`")).collect();
        let packages = packages.join(", ");
        writeln!(page, "| {} | {packages} | {} |", layer.name, layer.what).unwrap();
    }
    page.push_str(
        "
`hitari-python` is the Rust half of the `hitari` package on PyPI. The control service and the
libraries only meet over HTTP, so there is no arrow between them.

`cargo test -p hitari-layers` fails when a package depends on its own layer or one above, is in no
layer, or when this page is out of date.
",
    );
    page
}
