# hitari-control

The control service and the command line tool of [Hītari](https://github.com/hardbyte/hitari), which sets the log and trace levels of a
running service for a while, without a restart. This is an early preview.

It needs Rust 1.95 or later:

    cargo install hitari-control --bin kubectl-hitari
    kubectl hitari set shop --level debug --target shop::prices --for 20m

- `kubectl-hitari` sets levels, shows the ones that are set, and ends them early.
- `hitari-control` runs in the cluster, and needs the resources in Hītari's Helm chart. The
  [main README](https://github.com/hardbyte/hitari#readme) says how to set it up.

The library part is for these two, and its interface changes without notice.
