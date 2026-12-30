# Troubleshooting

`kubectl hitari list` shows the state of each override, and why it has no effect. `--ended` also shows those
that are over.

## The service isn't listed

`kubectl hitari services` lists the services that ask for levels, in namespaces that have a policy. If one
is missing:

- **Look for `Can't ask about overrides` in its log.** Then it can't reach the control service.
- **Look at its namespace.** It is that of the pod, or `POD_NAMESPACE`.
- **Look at the policy.** One with `services` only lists those.
- **Check that it calls `follow`,** and that its library is there in the version that runs.

## It changed nothing yet

Every instance confirmed the override, but no record or span was changed so far. That is as expected if
nothing happened that it is about. If something did:

- **Check the names of modules.** A name is the start of a target, such as `shop::prices` in Rust or
  `shop.prices` in Python.
- **Check the names of attributes.** They are those of the log record, or of a span around it. An attribute
  that isn't there makes a comparison [neither true nor false](levels.md#conditions).
- **Check the usual level.** If the module is at `debug` anyway, setting `debug` adds nothing.
- **Send a new request.** The attributes of spans that are older than the override are not known.
- **Look for another filter.** An `EnvFilter` for all layers drops what an override adds.

## The status says that records arrive, but they don't

The service wrote them. What comes after it can still drop them:

- **A Collector or an agent that drops detailed logs** still does.
- **An exporter's queue** can be full. See [How much it adds](safety.md#how-much-it-adds).
- **Head sampling** still holds. A request that isn't sampled gets no extra spans. Logs are not affected.

## Messages

| Message | Means |
| --- | --- |
| no instance of … asks for levels in this namespace | The name is wrong, or the service doesn't run or isn't set up. It names others that do ask. |
| this service has no traces that Hītari can change | It has no output with a filter for traces. The same goes for logs. |
| this service's Hītari library is too old for … | Update the library in the service. |
| this service never changes … | The service's own code protects that module. |
| … has 5 overrides in force, which is the most allowed | This one waits until another ends. `maxActiveEach` in the policy sets how many. |
| The resource definitions in the cluster are older than this command | [Upgrade](install.md#upgrade), the definitions first. |

## Known limits

- It is only for Rust and Python, and only on Kubernetes.
- Each service must know the attribute itself. A customer that only the front end knows can't be chosen in
  the services behind it.
- An added span is judged by the spans around it, as its own fields are not known in time. If a condition
  depends on those, the span is not made.
