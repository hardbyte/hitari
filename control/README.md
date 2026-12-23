# hitari-control

The control service and the command line tool of [Hītari](https://github.com/hardbyte/hitari), which turns the logs and traces of a
running service up for a while, without a restart. This is an early preview.

It needs Rust 1.95 or later:

    cargo install hitari-control --bin kubectl-hitari
    kubectl hitari up shop --target shop::prices --for 20m --reason "wrong prices"

- `kubectl-hitari` asks for more detail, shows what is raised, and ends it early.
- `hitari-control` runs in the cluster, and needs the resources in Hītari's Helm chart. The
  [main README](https://github.com/hardbyte/hitari#readme) says how to set it up.

The library part is for these two, and its interface changes without notice.
