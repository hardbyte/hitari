# Install

It needs Kubernetes 1.30 or later, and Helm 3.8 or later.

## The cluster

    helm install hitari oci://ghcr.io/hardbyte/charts/hitari -n hitari-system --create-namespace

This runs one small control service, which services ask about levels. The image is
`ghcr.io/hardbyte/hitari`, for x86_64 and ARM. If your cluster can't read from there, copy it to a
registry that it can read, and add `--set image=` with its new name.

| Value | Says | Default |
| --- | --- | --- |
| `image` | the image, with its tag | the one released with the chart |
| `imagePullPolicy` | when to pull it | `IfNotPresent` |
| `resources` | what the control service gets | 20m CPU, 32 to 128 MiB |
| `retention` | how long overrides stay after their end | `3d` |
| `admission` | whether to check [who sets a level](permissions.md) | `true` |

## Who may set levels

Nothing can be changed in a namespace until it has a `TelemetryOverridePolicy`. The example has one that
allows everything, a stricter one, and a role for whoever may use them. For services in the namespace
`shop`:

    kubectl apply -n shop -f https://raw.githubusercontent.com/hardbyte/hitari/main/examples/policies.yaml
    kubectl create rolebinding levels --role=hitari-requester --user=ana -n shop

[Permissions](permissions.md) has more about both.

## The command line tool

For a Mac with Apple silicon:

    curl -fsSL https://github.com/hardbyte/hitari/releases/latest/download/kubectl-hitari-aarch64-apple-darwin.tar.gz |
        sudo tar xz -C /usr/local/bin kubectl-hitari

For others, the name has this instead of `aarch64-apple-darwin`:

- `x86_64-apple-darwin` for an Intel Mac
- `x86_64-unknown-linux-musl` for Linux on x86_64
- `aarch64-unknown-linux-musl` for Linux on ARM

The [release](https://github.com/hardbyte/hitari/releases/latest) also has their checksums. With Rust
1.95 or later, `cargo install hitari-control --bin kubectl-hitari` builds it instead.

Next, [set up a service](services.md).

## Upgrade

Update the resource definitions first, as Helm doesn't do that:

    helm show crds oci://ghcr.io/hardbyte/charts/hitari | kubectl apply --server-side --force-conflicts -f -
    helm upgrade hitari oci://ghcr.io/hardbyte/charts/hitari -n hitari-system

**From 0.3.0:** roles need the verb `patch` on `telemetryoverrides`, as in `examples/policies.yaml`.
Without it, ending an override early deletes it.
