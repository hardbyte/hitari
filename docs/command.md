# The command and the page

    kubectl hitari services
    kubectl hitari set shop --logs shop::prices=debug,sqlx=warn --when 'customer.id == "42"' --for 20m
    kubectl hitari list
    kubectl hitari end shop-dkn57

| Command | Does |
| --- | --- |
| `services` | shows which services can be changed, and their usual levels |
| `set` | sets [levels](levels.md), waits until every instance confirms, and says what that did so far |
| `list` | shows the overrides that are in force, or also those that are over with `--ended` |
| `end` | ends one early |
| `ui` | does all of this on [a page](#the-page) |

**It changes the cluster of your current context,** and prints which that is. `--context` names another
one, and `-n` the namespace. Options come after `hitari`, as kubectl takes none before the name of a
plugin.

A level starts within a few seconds, and ends on time. When someone ends it early, that takes up to 5
seconds.

## Options of `set`

| Option | Says | Default |
| --- | --- | --- |
| `--logs`, `--traces` | [the levels](levels.md#what-to-change). At least one is needed. | as usual |
| `--when` | [the condition](levels.md#conditions) | everything |
| `--for` | how long | that of the policy |
| `--try` | [try it](#try-it-first) for 30 seconds | no |
| `--reason` | why, for whoever finds it later | none |
| `--policy` | which [policy](permissions.md) to use | `default` |
| `--wait` | how long to wait until every instance confirms | `30s` |
| `--watch` | how long to then wait for a first effect | `15s` |

- **If no instance of the service runs within `--wait`, it ends the override again.** To set a level for a
  service that starts later, use a longer one.
- **In a script, `--watch 0s`** returns as soon as every instance has confirmed.
- **It fails** when an instance refuses the override, or not all of them confirm it in time. The message
  says whether it stays in force.

## Try it first

    kubectl hitari set shop --logs debug --try

This sets the levels for 30 seconds, and says about how many extra records and spans there are per second,
over all instances. It also says when an instance reached its [limit](safety.md).

- **The extra records are really written.** Hītari can't count them without that.
- **The number is for the traffic of those seconds.** The instances tell their counts every 5 seconds, so
  it is from about 20 of the 30.
- **A lower level can't be tried,** as that would lose records. If that is fine, use `--for 30s`.

The page has a button for this.

## The page

    kubectl hitari ui

![The page: the services of a namespace, the levels set on them with the time left, and a form to set one](images/page.png)

This serves a page on your own machine and prints its address. The page shows the services of a
namespace, which levels are changed on each and for how long. It has a form to set one, and a button to
end each. It also shows the same as a command that names the cluster.

- **It acts as you.** It uses your kubeconfig and your rights, so the cluster needs nothing more.
- **Only you can use it.** It listens on this machine only, and the address has a secret that each request
  must carry.
- **Fields or text.** The fields cover one level, some modules, and conditions joined with "all" or "any".
  "Edit as text" is for the rest: different levels for logs and traces, or any condition in CEL. It is
  checked as you type.

`kubectl hitari ui --demo` shows it with made-up services, without a cluster. That is what the picture
has.

[The Grafana plugin](../grafana/README.md) is an early one. It has the same form beside a log line, a span,
a panel or an alert.

## Without the command

The command makes a `TelemetryOverride`. An alert, a script or an agent can make one too, and its `status`
says what became of it. [`examples/override.yaml`](../examples/override.yaml) is one.
Put your own user name in its `requestedBy`:

    kubectl create -n shop -f examples/override.yaml

An override can't be edited, so end it and make another one. To end one, set `spec.endedBy` to your own
user name:

    kubectl patch telemetryoverride shop-dkn57 --type=merge -p '{"spec": {"endedBy": "ana"}}'

`kubectl delete` ends it too, but leaves no record. [Resources](resources.md) has all the fields.
