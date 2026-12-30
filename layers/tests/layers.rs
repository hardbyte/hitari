use hitari_layers::{Graph, LAYERS, Layer, page, problems, read, root};

#[test]
fn no_package_depends_on_its_own_layer_or_one_above() {
    let problems = problems(LAYERS, &read(root()));
    assert!(problems.is_empty(), "\n{}\n", problems.join("\n"));
}

#[test]
fn the_page_is_up_to_date() {
    let written = std::fs::read_to_string(root().join("LAYERS.md")).unwrap();
    assert!(
        written == page(LAYERS, &read(root())),
        "run `cargo run -p hitari-layers --example graph`"
    );
}

#[test]
fn each_mistake_is_found() {
    let layer = |name, packages| Layer {
        name,
        what: "",
        packages,
    };
    let layers = [
        layer("Top", &["app", "gone"] as &[_]),
        layer("Middle", &["left", "right"]),
        layer("Bottom", &["base", "app"]),
    ];
    let graph: Graph = [
        ("app", &["left"] as &[&str]),
        ("base", &["right"]),
        ("left", &["right", "base"]),
        ("new", &["base"]),
        ("right", &[]),
    ]
    .into_iter()
    .map(|(package, needs)| (package.into(), needs.iter().map(|&n| n.into()).collect()))
    .collect();
    assert_eq!(
        problems(&layers, &graph),
        [
            "gone is in Top, but doesn't exist",
            "app is in both Top and Bottom",
            "app (Bottom) depends on left (Middle), which is not in a layer below",
            "base (Bottom) depends on right (Middle), which is not in a layer below",
            "left (Middle) depends on right (Middle), which is not in a layer below",
            "new is in no layer",
        ]
    );
}

#[test]
fn the_library_for_blood_has_the_version_of_the_others() {
    let read = |path: &str| std::fs::read_to_string(root().join(path)).unwrap();
    let manifest = read("core/Cargo.toml");
    let version = manifest
        .lines()
        .find_map(|line| line.strip_prefix("version = "))
        .unwrap();
    for (path, before) in [
        ("blood/hitari/package.blood", "version: "),
        ("blood/demo/package.blood", "version: "),
        ("blood/hitari/follow.blood", "VERSION: str = "),
    ] {
        assert!(read(path).contains(&format!("{before}{version}")), "{path}");
    }
}
