# Install

You need:

- **Kubernetes 1.30 or later,** and Helm 3.8 or later.
- **The rights of a cluster admin,** for the first step only. The chart has resource definitions, a cluster role
  and admission policies.
- **Services in Rust or Python** that you can add a library to. They must be able to reach the control
  service in `hitari-system`, so allow that if you have network policies.

A level can only be set after all four steps:

1. [Install the control service](#1-the-control-service), once in each cluster.
2. [Say who may set levels](#2-who-may-set-levels), in each namespace.
3. [Set up each service](#3-the-services).
4. [Install the command line tool](#4-the-command-line-tool), for each person.

## 1. The control service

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

## 2. Who may set levels

Nothing can be changed in a namespace until it has a `TelemetryOverridePolicy`. The example has one that
allows everything, a stricter one, and a role for whoever may use them. For services in the namespace
`shop`:

    kubectl apply -n shop -f https://raw.githubusercontent.com/hardbyte/hitari/main/examples/policies.yaml
    kubectl create rolebinding levels --role=hitari-requester --user=ana -n shop

`ana` is the user name that `kubectl auth whoami` shows for that person. `--group` is for a group instead.
This says `yes` if it worked:

    kubectl auth can-i use telemetryoverridepolicies.hitari.dev -n shop --as=ana

[Permissions](permissions.md) has more about both.

## 3. The services

Each service needs a few lines of code and a deploy. [Set up a service](services.md) has them.

## 4. The command line tool

For a Mac with Apple silicon:

    curl -fsSL https://github.com/hardbyte/hitari/releases/latest/download/kubectl-hitari-aarch64-apple-darwin.tar.gz |
        sudo tar xz -C /usr/local/bin kubectl-hitari

For others, the name has this instead of `aarch64-apple-darwin`:

- `x86_64-apple-darwin` for an Intel Mac
- `x86_64-unknown-linux-musl` for Linux on x86_64
- `aarch64-unknown-linux-musl` for Linux on ARM

The [release](https://github.com/hardbyte/hitari/releases/latest) also has their checksums. With Rust
1.95 or later, `cargo install hitari-control --bin kubectl-hitari` builds it instead.

Then check all four steps. This lists the services whose levels can be set, with their usual levels:

    kubectl hitari services -n shop

If one is missing, see [Troubleshooting](troubleshooting.md#the-service-isnt-listed).

## Upgrade

Update the resource definitions first, as Helm doesn't do that:

    helm show crds oci://ghcr.io/hardbyte/charts/hitari | kubectl apply --server-side --force-conflicts -f -
    helm upgrade hitari oci://ghcr.io/hardbyte/charts/hitari -n hitari-system

**From 0.3.0:** roles need the verb `patch` on `telemetryoverrides`, as in `examples/policies.yaml`.
Without it, ending an override early deletes it.
