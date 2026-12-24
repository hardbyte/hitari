# Resources

Both are in the API group `hitari.dev/v1alpha1`, and belong to a namespace. `kubectl explain
telemetryoverride.spec` says the same as this page, for the version in your cluster.

## TelemetryOverride

Other levels for one service, for a while. `kubectl hitari set` makes one. It can't be edited, except to end
it with `endedBy`.

```yaml
apiVersion: hitari.dev/v1alpha1
kind: TelemetryOverride
metadata:
  generateName: shop-
spec:
  requestedBy: ana
  service: shop
  logs: shop::prices=debug
  when: customer.id == "42"
  duration: 20m
```

### Spec

| Field | Says | Without it |
| --- | --- | --- |
| `service` | what the service calls itself | it is refused |
| `requestedBy` | your own user name, which `kubectl auth whoami` shows | it is refused |
| `logs` | [the levels](levels.md#levels) for logs | logs stay as usual |
| `traces` | the levels for traces | traces stay as usual |
| `when` | [the condition](levels.md#conditions), in CEL | all records and spans |
| `duration` | how long, such as `90m` | the default of the policy |
| `reason` | why, for whoever finds it later | |
| `policyRef.name` | which policy permits it | `default` |
| `endedBy` | who ends it early. Setting it ends the override. | it ends on time |

At least one of `logs` and `traces` is needed.

### Status

| Field | Says |
| --- | --- |
| `phase` | `Pending`, `Active`, `Ended` or `Denied` |
| `message` | the same in words, and why it has no effect |
| `waitsUntil` | while it is pending, when it gives up |
| `expiresAt` | when it ends. It is set when it becomes active, and never moves. |
| `endedAt` | when it ended |
| `instances` | how many instances of the service run |
| `confirmed` | how many of them follow it |
| `refused` | how many can't, such as with an old library |
| `problem` | why an instance refused it, or follows only a part |
| `logsAdded`, `logsRemoved` | log records that it added, and usual ones that it held back |
| `spansAdded`, `spansRemoved` | the same for spans |
| `skipped` | records, spans and events that it didn't add, as they were [over the limit](safety.md#how-much-it-adds) |

The counts are over all instances. A record that goes to several outputs counts once.

## TelemetryOverridePolicy

What may be changed in its namespace. [Permissions](permissions.md) says how to use it.

```yaml
apiVersion: hitari.dev/v1alpha1
kind: TelemetryOverridePolicy
metadata:
  name: strict
spec:
  maxLevel: debug
  except: ["shop::cards"]
  duration:
    default: 15m
    max: 1h
```

### Spec

| Field | Says | Default |
| --- | --- | --- |
| `services` | the services that may be changed | all in the namespace |
| `maxLevel` | the most detailed level, for logs and for traces | `trace` |
| `except` | modules to leave alone. Each is the start of a target. | none |
| `duration.default` | how long, for an override that doesn't say | `30m` |
| `duration.max` | the longest, at most `7d` | `8h` |
| `maxActiveEach` | how many overrides one person can have in force. More wait. | `5` |

### Status

`services` lists the services that ask for levels, of those that the policy allows. It has at most 200:

| Field | Says |
| --- | --- |
| `name` | what the service calls itself |
| `instances` | how many run |
| `usualLogs` | its levels for logs without overrides. It is missing if it has no logs that can be changed. |
| `usualTraces` | the same for traces |
