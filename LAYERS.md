<!-- Written by `cargo run -p hitari-layers --example graph`. Change `layers/src/lib.rs` instead. -->

# Layers

Each package is in one layer, and depends only on packages in the layers below. An arrow goes from
a package to one that it depends on.

```mermaid
flowchart TB
    subgraph layer0["Checks"]
        hitari-layers
    end
    subgraph layer1["Gateway programs"]
        arrow-engine
        hitari-operator
    end
    subgraph layer2["Gateway"]
        hitari-gateway
    end
    subgraph layer3["Demo"]
        hitari-demo
    end
    subgraph layer4["Control"]
        hitari-control
    end
    subgraph layer5["OpenTelemetry"]
        hitari-opentelemetry
    end
    subgraph layer6["Libraries"]
        hitari-python
        hitari-tracing
    end
    subgraph layer7["Core"]
        hitari-core
    end
    layer0 ~~~ layer1
    layer1 ~~~ layer2
    layer2 ~~~ layer3
    layer3 ~~~ layer4
    layer4 ~~~ layer5
    layer5 ~~~ layer6
    layer6 ~~~ layer7
    arrow-engine --> hitari-gateway
    hitari-control --> hitari-core
    hitari-demo --> hitari-opentelemetry
    hitari-demo --> hitari-tracing
    hitari-opentelemetry --> hitari-tracing
    hitari-operator --> hitari-gateway
    hitari-python --> hitari-core
    hitari-tracing --> hitari-core
```

| Layer | Packages | What it is |
| --- | --- | --- |
| Checks | `hitari-layers` | This check. It is at the top, so that nothing can need it. |
| Gateway programs | `arrow-engine`, `hitari-operator` | What runs the gateway. Paused, like the gateway. |
| Gateway | `hitari-gateway` | The tail sampling experiment. It is above the product, so that the product can't need it. |
| Demo | `hitari-demo` | Services to try Hītari on. |
| Control | `hitari-control` | The control service, `kubectl hitari` and its page. |
| OpenTelemetry | `hitari-opentelemetry` | What needs a certain version of OpenTelemetry's SDK, which often changes. So `hitari-tracing` needs none. |
| Libraries | `hitari-python`, `hitari-tracing` | What a service adds, one for each language. They must stay small, so they can't need the control service. |
| Core | `hitari-core` | What the libraries share. |

`hitari-python` is the Rust half of the `hitari` package on PyPI. The control service and the
libraries only meet over HTTP, so there is no arrow between them.

`cargo test -p hitari-layers` fails when a package depends on its own layer or one above, is in no
layer, or when this page is out of date.
