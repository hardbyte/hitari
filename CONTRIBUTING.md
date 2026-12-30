# Contributing

    cargo test --workspace
    cd python && uv run pytest
    cd blood && blood check && blood lint && blood test

## Where things are

| Directory | Has |
| --- | --- |
| `core/` | what the libraries share |
| `tracing/`, `python/` | the libraries for services, in Rust and Python |
| `blood/` | the library for services in Blood, and its demo. It shares no code with the others. |
| `opentelemetry/` | what the Rust library needs OpenTelemetry's SDK for |
| `control/` | the control service, `kubectl hitari` and its page |
| `chart/` | the Helm chart, with the resource definitions |
| `demo/`, `examples/` | services to try it on |
| `layers/` | the check of [the layers](LAYERS.md) |
| `docs/` | [the documentation](docs/README.md) |
| `site/` | [the website](site/README.md), which goes out from `main` |
| `gateway/` | [an experiment](gateway/README.md) with tail sampling. Work on it is paused, and nothing else needs it. |

`control/src/overrides.rs` decides about overrides, and `control/src/main.rs` runs that.

Each package is in a layer, and depends only on the layers below. `cargo test` checks it. A new package
needs a layer in `layers/src/lib.rs`.

## The resources

After a change to `control/src/crd.rs`, write the definitions again, and describe new fields in
[`docs/resources.md`](docs/resources.md). A test checks that each is there.

    cargo run -p hitari-control --example crdgen > chart/crds/hitari.yaml

## Test on a cluster

    tests/cluster.sh

It needs a kind cluster that has the images `hitari:test` and `hitari-python:test`, and the command line tool
in `target/release` or `$HITARI`:

    docker build -t hitari:test .
    docker build -f python/Dockerfile -t hitari-python:test .
    kind load docker-image hitari:test hitari-python:test
    cargo build --release -p hitari-control

`tests/blood.sh` does the same for the library for Blood. It needs `hitari:test` and this image:

    docker build -t hitari-blood:test blood

`tests/chaos.sh` breaks the parts around a busy service for about 6 minutes: it stops containers and the
Kubernetes API, and drops packets. It needs the same images, and a kind cluster with a worker that nothing
else uses.

## Release

See [RELEASING.md](RELEASING.md).
