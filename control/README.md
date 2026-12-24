# hitari-control

The control service and the command line tool of [Hītari](https://github.com/hardbyte/hitari), which sets the levels of a running
service's logs and traces for a while, without a restart. This is an early preview.

[Install](https://github.com/hardbyte/hitari/blob/main/docs/install.md) says how to get both without
Rust. With Rust 1.95 or later:

    cargo install hitari-control --bin kubectl-hitari
    kubectl hitari set shop --logs shop::prices=debug --for 20m

- `kubectl-hitari` sets levels, shows the ones that are set, and ends them early.
- `hitari-control` runs in the cluster, and needs the resources in Hītari's Helm chart.

The library part is for these two, and its interface changes without notice.
