# Try it

## Without a cluster

    cargo run -p hitari-control --bin kubectl-hitari -- ui --demo

This serves [the page](command.md#the-page) with made-up services. Nothing is changed anywhere.

## With a demo shop

    demo/local.sh

This builds the image, installs Hītari and a demo shop on a local cluster, sends the shop some orders
and starts the page. It needs `docker`, `kubectl`, `helm` and `cargo`.

- **It uses the cluster of your current context.** `CONTEXT=orbstack demo/local.sh` names another one.
- **It works with OrbStack, Docker Desktop and kind,** and refuses any other.
- **`demo/local.sh down` removes it,** except the resource definitions and an empty namespace.

The script prints a command that follows the shop's logs. Set `shop::prices` to `debug` for customer 42 on
the page, and the lines about prices appear there.

## With Grafana, Loki and Tempo

[`examples/bookapp`](../examples/bookapp/README.md) does the same with a larger app, which has its own
Grafana. There you see the extra logs and spans arrive.
