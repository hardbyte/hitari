# Permissions

Two things decide who may set what: a `TelemetryOverridePolicy` says what may be changed in its
namespace, and Kubernetes' own roles say who may use that policy.

## What may be changed

Without a policy in a namespace, nothing can be changed there. This one allows everything:

```yaml
apiVersion: hitari.dev/v1alpha1
kind: TelemetryOverridePolicy
metadata:
  name: default
spec: {}
```

| Field | Says | Default |
| --- | --- | --- |
| `services` | which services | all in the namespace |
| `maxLevel` | the most detailed level, for logs and for traces | `trace` |
| `except` | modules to leave alone | none |
| `duration.default`, `duration.max` | how long, at most 7 days | `30m`, `8h` |
| `maxActiveEach` | how many overrides one person can have at a time. More wait. | `5` |

- **Deleting a policy, or making it stricter, ends the overrides that it no longer allows.**
- **A policy limits detail, and not silence.** Whoever may use it can also hold back errors.
- **A namespace can have several.** `kubectl hitari set` uses the one named `default`, unless `--policy`
  names another.

## Who may do it

Whoever has the verb `use` on a policy may set levels with it, and end any of its overrides early, also
those of others. [`examples/policies.yaml`](../examples/policies.yaml) has a role for that. Bind it to
whoever needs it:

    kubectl create rolebinding levels --role=hitari-requester --user=ana -n shop

The role covers all policies of its namespace. For only some of them, add `resourceNames` to its second
rule.

The chart's admission policies check this. They also check that `requestedBy` and `endedBy` are the
user's own name, so the record says who it really was. With `admission: false` in the chart's values, anyone who may
create a `TelemetryOverride` can use every policy in its namespace, in anyone's name.

## What Hītari itself may do

- **The control service** reads the two resources, writes their status and deletes old ones. It can't
  read secrets or change your services.
- **The command and the page** act with your own rights.
- **Services** need no rights in Kubernetes. They ask the control service over HTTP, without a token. See
  [Safety](safety.md#the-network).
