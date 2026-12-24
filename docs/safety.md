# Safety

## Secrets and personal data

Detailed levels can log passwords, tokens and personal data, and Hītari can't recognise them.

- **Redact in the pipeline,** as for all other logs. Standard output doesn't pass through that.
- **A policy** can limit the level with `maxLevel`, or leave out modules with `except`. See
  [Permissions](permissions.md#what-may-be-changed).
- **A service** can protect a module in its own code, with `Dial::with_never`, or `never` in Python.

None of this is on by default.

## Hidden errors

`--logs off` holds back all log records of a service, errors too. `--logs shop=off` does so for one module.
Alerts that count errors in logs then see none.

## How much it adds

- **Each output of an instance gets at most 1,000 extra records, spans and events on spans a second.** The
  status says how many were skipped. `Dial::with_extra_per_second` changes the limit, or
  `extra_per_second` in Python.
- **What it adds can push out usual logs.** An exporter keeps records in a queue and drops what doesn't fit,
  so a slow collector loses usual records too. To prevent that, give what is added
  [a queue of its own](services.md#a-queue-for-what-overrides-add).
- **The status still counts what a queue drops.**
- **A collector has a queue too,** and drops what doesn't fit. What is added has an exporter of its own, so
  you can send it to another endpoint of the collector.

## When something fails

| What fails | What happens |
| --- | --- |
| The control service | What is changed stays so until its end. New overrides wait. An instance that starts meanwhile has its usual level, until the service is back. |
| The Kubernetes API | The same, but instances that start still hear what was in force. |
| An instance | It takes up what is in force when it starts, from its first record on if it calls `Dial::wait`. |

The control service runs once. When its machine fails, Kubernetes takes a minute or two to start
another.

## The record

Overrides stay for 3 days after their end, with who made them and who ended them early.
`kubectl hitari list --ended` shows them. One that is deleted, such as with `kubectl delete`, is gone at
once, and only the control service's log has it. The chart's `retention` changes the 3 days.

## The network

A service asks the control service over plain HTTP, without a token. So anything that can reach the control
service can read which levels are changed and for which attributes, such as the id of a customer. It can also
claim to be an instance. Limit that with a NetworkPolicy if it matters.
