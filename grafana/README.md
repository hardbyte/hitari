# Hītari in Grafana

This is a Grafana app plugin. You set a service's log and trace level from where you look at
its logs and traces, and what it then writes arrives in the same place. It is an early prototype,
tried with Grafana 13.4.

| In Grafana | What it adds |
| --- | --- |
| A log line's details | links beside the service and the module |
| A span's details | the same, and links beside its attributes, such as `customer.id` |
| Explore's Add menu and a panel's menu | a link, if the queries name one service |
| The command palette | Set level of a service |
| Alerting | a contact point that sets a level when an alert fires |
| Dashboards | a data source that marks when a level was changed, and lists the services for a variable |
| Its own page | which levels are changed, by whom and for how long, with a button to end it |

The links open a form in place that is filled in already, for example with the module of a log line.
You can write any rule of Hītari's there:

- **Logs and Traces:** a level for either or both. It is for all modules, or for some as in `RUST_LOG`,
  such as `shop::prices=trace,sqlx=warn`. It can be more or less detailed than usual.
- **Only where:** a condition in CEL, such as `customer.id == "42" || order.total > 500`.

The form then shows how many instances confirmed.

## Who may do what

The plugin has no rules of its own. Its backend creates the same `TelemetryOverride` resources as
`kubectl hitari`, and Kubernetes decides:

- **Each person has their own name in Kubernetes.** Grafana impersonates a service account named
  after their login, in the namespace `hitari-grafana-people`. These accounts exist only as names.
  So the limits and audit log of Hītari work for each person.
- **Each role in Grafana is a group in Kubernetes:** `hitari:grafana:viewer`, `hitari:grafana:editor`
  and `hitari:grafana:admin`. `namespace.yaml` lets viewers look, and editors and admins set
  levels and end them.
- **Grafana can't become anyone else.** `rbac.yaml` lets it impersonate only these names and groups.
  Whoever controls Grafana can still act as any of its people, but only in Hītari.
- **Everyone has to sign in.** An anonymous visitor sees and changes nothing.

The role is the one in the current organisation of Grafana. So don't enable the plugin in an
organisation whose admins should not set levels.

## Install

Do the first two steps where Grafana runs:

1. Build the plugin in the root of the repository, with
   `docker build -t hitari-grafana -f grafana/Dockerfile .`. Copy `/plugin` from that image to
   `hardbyte-hitari-app` in Grafana's plugins. `demo/telemetry.patch.yaml` does that with an init
   container.
2. It is not signed, so set `GF_PLUGINS_ALLOW_LOADING_UNSIGNED_PLUGINS` to
   `hardbyte-hitari-app,hardbyte-hitari-datasource`.

Do the next two in each cluster whose services you set levels of. They can be other clusters than
Grafana's, and Hītari is only needed there:

3. Apply `rbac.yaml` and `remote.yaml`. They make a service account that Grafana acts as, and a
   token for it. If Grafana runs in this cluster, put its own service account in `rbac.yaml`
   instead, and leave out `remote.yaml`.
4. Apply `namespace.yaml` in each namespace with such services, with `examples/policies.yaml`.

Then enable the app, and add the data source, as `demo/apps.yaml` and `demo/datasources.yaml` do.
Without more settings the plugin uses the cluster that Grafana runs in. Otherwise name the clusters
where the app is enabled:

```yaml
apiVersion: 1
apps:
  - type: hardbyte-hitari-app
    disabled: false
    jsonData:
      clusters:
        - name: apps
          url: https://apps.example.com:6443
          ca: $__file{/etc/hitari/ca.crt}
    secureJsonData:
      token.apps: $__file{/etc/hitari/token}
```

The files are the two values of the Secret that `remote.yaml` makes:

    kubectl -n hitari-system get secret hitari-grafana -o jsonpath='{.data.token}' | base64 -d
    kubectl -n hitari-system get secret hitari-grafana -o jsonpath='{.data.ca\.crt}' | base64 -d

- **Grafana's backend must reach the Kubernetes API of each cluster.** Browsers and the services
  need no new connection.
- **The token can only do what `rbac.yaml` allows,** but it doesn't expire. For a cluster that
  accepts short-lived tokens of Grafana's, set `tokenFile` to a file that something keeps fresh,
  instead of `token.apps`. The plugin reads it again for each request.
- **Leave out `ca`** if the API has a certificate that the usual authorities signed.
- **A cluster that can't be reached** shows a warning, and the others go on working.
- **The same name helps.** If telemetry has the attribute `k8s.cluster.name`, use its value as the
  name here. Links then pick the right cluster when a service runs in several.

## See what it matches before you set it

The form has a button *See what it matches*. It looks at up to 200 recent log records and 30 recent
traces of the service, with your own access to Loki and Tempo. For logs and for traces it shows how
many match, and links to three of them. With each change in the form it counts again. It decides with the
code of the services themselves, compiled to WebAssembly.

It only knows what is stored already:

- Records that are too detailed for the usual level aren't stored. So it can't say how many more there
  will be. A trial shows that.
- When nothing stored has an attribute, the result is *not known* and not zero.
- A record is judged with the spans around it, which come from its trace. Without that, an attribute
  that the record doesn't have itself is not known.
- When a span gets an attribute after it started, the service knows it from then on. The preview counts
  it from the start, and so can show too many matches.

Loki must have the service as the label `service_name`, and Tempo as `service.name`.

The button *Try for 30 seconds* really sets the level, so the extra records are written. It shows about
how many there are per second over all instances, and says so when an instance reached its limit.
The button is missing when some module would write less than usual, because its records would be lost.
The preview counts those without a trial.

## Set a level when an alert fires

Make a service account in Grafana with the role Editor, and a token for it. Add a webhook contact
point with the URL `<Grafana>/api/plugins/hardbyte-hitari-app/resources/alerts` and that token as
the Bearer credentials. Send only the alerts there that should set a level. They need these:

| Label or annotation | Says | Without it |
| --- | --- | --- |
| label `service_name` or `service` | which service | no level is set |
| label `k8s_namespace_name` or `namespace` | where it runs | the one namespace that has it |
| label `k8s_cluster_name` or `cluster` | which cluster, as named in the settings | the one cluster that has it |
| annotation `hitari_logs` | the level of the logs, also as in `RUST_LOG` | `debug`, if `hitari_traces` is missing too |
| annotation `hitari_traces` | the same for the traces | as usual |
| annotation `hitari_when` | only where this holds, in CEL | everywhere |
| annotation `hitari_for` | how long | the default of the policy |

An alert sets the level once each time that it starts, however long it fires, also when someone ends
that early. Hītari 0.3.0 and older keep no record of that, so there the next reminder of the same alert
sets it again.

To use the value of a label in `hitari_when`, let Grafana quote it:
`customer.id == {{ printf "%q" $labels.customer_id }}`. Otherwise a value with a quote in it could
change the condition.

An alert can also only link to the filled-in form, for example as its runbook URL:

    <Grafana>/a/hardbyte-hitari-app?service=shop&logs=shop::prices=debug&when=customer.id%20%3D%3D%20%2242%22

## Mark it on a dashboard

Add an annotation query with the Hītari data source. Its service is a name, a regular expression or
a variable. With Hītari 0.3.0 and older, what was ended early leaves no
mark.

## Limits

- The links on log lines and spans use extension points that Grafana exports but does not document.
  They may change.
- Log lines have no links for attributes, because Loki changes `customer.id` to `customer_id`.
- When several policies allow a service, it uses the one named `default`, or else the first.

## Try it

    examples/bookapp/run.sh up
    grafana/demo/run.sh
    examples/bookapp/run.sh show

Sign in as `admin` with the password `admin`.

## Development

    rustup target add wasm32-unknown-unknown
    npm ci && npm run build:preview && npm run check && npm test && npm run build
    go test ./backend
