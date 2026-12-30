# Hītari for Blood

Sets the levels of a running [Blood](https://github.com/anomalyco/blood) service's logs and traces for a
while, without a restart. The [main README](../README.md) says how to ask for that, and how to set up the
control service that this needs in the cluster.

    blood pkg add github:hardbyte/hitari --branch main --path blood/hitari \
        --caps Clock,Env,Fs,Net,Process,Random,Scheduler

Blood first prints some `Grant`s, for the packages that this one needs. Add them to your `package.blood`, and
run the command again. It is all in Blood, and uses no C. It needs Blood 0.0.28. Blood changes often before its 1.0, so each version of
this library is for one version of Blood. This is an early preview.

## Use it

```blood
pub fn main() fails { hitari.BadLevels, http.RouteConflict, std.sys.IoError } {
    let dial = hitari.Dial.new("shop", "info,sql=warn")?
    defer dial.close()
    provide {
        std.sys.Host,
        std.tasks.PoolTasks,
        std.Log.Null,
        log.Stderr(log.Stderr.Config { format: .Json, min_level: .Trace }),
    } {
        let signals = std.sys.Signals.open([.Int, .Term])?
        defer signals.close() ?? ()
        hitari.follow(dial, "http://hitari-control.hitari-system") { =>
            provide { hitari.Filter(dial) } { serve(signals)? }
        }
    }
}
```

`shop` is the name to change it by, best the same as its `service.name`. `info,sql=warn` is the usual level.

- **`hitari.Filter` goes after the sinks.** What it lets through reaches all of them, such as `log.Stderr` and
  `otel.http.LogSink`.
- **Give each sink a `min_level` of `.Trace`.** It would drop what an override adds otherwise. The usual level
  is the dial's.
- **`hitari.follow` goes around the filter,** and lasts as long as its body. It tells of each change through
  `std.Log`, which must show also when an override lowers the level.
- **Open your signals before `hitari.follow`.** It starts a thread, and a signal that this thread doesn't
  block ends the process at once.
- **Without an address, `hitari.follow(dial)` uses the environment variable `HITARI_URL`.** Where that isn't
  set, it only runs its body. So the same code runs on a developer's machine.

[`demo/main.blood`](demo/main.blood) is a full example. `hitari.Dial.Options` has the targets that no override
changes, the Kubernetes namespace, and the limit on what overrides add in a second.

## Name your targets

Levels go by the target of a record. `std.Log.info`, `std.Log.debug` and `std.Log.span` have none, so only a
level for everything is about them. To raise one part of a service, give it a name:

```blood
std.Log.log(.Debug, "shop.prices", "Counted the discount", [.Uint("cents", cents)])
let span = std.Log.span_at(.Debug, "shop.prices", .None, "discount")
```

    kubectl hitari set shop --logs shop.prices=debug --when 'customer.id == "42"' --for 20m

## Logs, traces and conditions

- **Events follow the levels for logs, and spans those for traces.** Neither changes the other. `log.Stderr`
  writes both, so an override for traces adds lines to it.
- **A condition looks at the fields of an event or span, and of the spans around it,** and at an event's
  message, as `message`. It doesn't see the fields that a span only gets at its end.
- **A span that isn't written isn't looked at.** So put `customer.id` on a span of a usual level. The same
  goes for spans that began before the override.
- **A forked task knows the span around it only if it is given to it,** as `parent` or `ctx`. That is so in
  all of `std.Log`.

## What it costs

Without an override, a record that isn't written takes about 7 ns, as only the usual level is compared.
While there is one, records that are more detailed than usual take a lock. That was about 45 ns on one thread
for a module that the override isn't about, and 150 ns with a condition. With four threads that did nothing
but log it was 0.7 to 2 µs each, as they wait for each other. This is on a cloud machine with 4 cores.

## What it doesn't have yet

- **A queue of its own for what overrides add.** `otel.http.LogSink` has one queue. With a slow collector,
  what an override adds can push out usual records. The limit in a second keeps that small.
- **A way to wait for the first answer** of the control service, as `Dial::wait` in Rust. So an override may
  miss how a service starts.

## Work on it

    cd blood
    blood check && blood lint && blood test
    HITARI_URL=http://localhost:8080 blood run reviews.main
