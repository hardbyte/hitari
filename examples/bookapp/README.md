# The book app

This runs [rust-telemetry-example](https://github.com/hardbyte/rust-telemetry-example) with Hītari
in it, on a cluster on your own machine. You raise a level and see the extra logs and spans
arrive in the example's Grafana, Loki and Tempo.

    examples/bookapp/run.sh

It needs `docker`, `kubectl`, `helm` and `cargo`, and a local cluster. That is OrbStack with
Kubernetes turned on, unless `CONTEXT` says otherwise: `docker-desktop` or `kind-...`. It names that
context in each command, whatever your current one is. The first run compiles two images, which takes
several minutes. It ends with two addresses: Grafana's, and that of Hītari's page.

| Command | Does |
| --- | --- |
| `run.sh` | builds, installs and shows it |
| `run.sh show` | shows it again, without building |
| `run.sh check` | raises something and looks for it in Loki and Tempo |
| `run.sh hitari ...` | runs `kubectl hitari ...` on it |
| `run.sh down` | removes it, except the resource definitions and an empty `hitari-system` |

## What to try

Open Grafana, and raise something on the page or here:

- **The SQL behind one book.** Every book is read all the time, but only book 3 gets detail:

      examples/bookapp/run.sh hitari up backend --target sqlx --where id=3 --for 5m --reason "book 3 is slow"

- **A span that is usually off.** The traces of `GET /books` get `get_all_books_from_db`:

      examples/bookapp/run.sh hitari up bookapp --target bookapp_dal --for 5m --reason "what reads the list?"

Logs take about 10 seconds to arrive, because the Collector sends them in batches. New traces can
take a minute to be found.

Give a module with `--level trace`. Without one, the example floods itself: it is built for
tokio-console, so Tokio writes an event for each step of each task. Those use up the limit of
1,000 a second.

## What differs from the example

`run.sh` clones the example at a fixed commit into `target/bookapp` and applies `bookapp.patch`:

- **`tracing_config.rs`** gives the spans, the exported logs and standard output a filter from one
  `Dial`. That is all that Hītari needs.
- **The usual level is `info`.** The example itself always writes `bookapp` at debug and trace, so
  there would be little left to raise.
- **The Collector doesn't read Docker's statistics,** because it has no Docker in the cluster.

`stack.yaml` has the services of the example's `docker-compose.yaml`. They keep nothing: when a
pod goes, so do its books or its telemetry.
