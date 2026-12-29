# Documentation

**Start**

- [Try it](try-it.md): the page in a minute without a cluster, or a demo shop on a local one.
- [Hītari and other ways](comparison.md): when to use it, and when `RUST_LOG`, the Collector or tail sampling.
- [Install](install.md): what you need, the four steps, and upgrades.
- [Set up a service](services.md): in Rust or Python.

**Use**

- [Levels and conditions](levels.md): what to ask for, and what it does to logs and to traces.
- [The command and the page](command.md): `kubectl hitari`, and scripts and agents that do the same.

**Run**

- [Permissions](permissions.md): who may set what.
- [Safety](safety.md): secrets, limits, and what happens when something fails.
- [Troubleshooting](troubleshooting.md): when a level has no effect.

**Look up**

- [Resources](resources.md): each field of `TelemetryOverride` and `TelemetryOverridePolicy`.
- [Protocol](protocol.md): how services hear about levels, for a library in another language.

The libraries have pages of their own: [Rust](../tracing/README.md) and [Python](../python/README.md).
