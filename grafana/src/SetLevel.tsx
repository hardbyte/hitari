import React, { useState } from 'react';
import { Alert, Button, Combobox, Field, Input, LoadingPlaceholder, RadioButtonGroup, Stack, Text } from '@grafana/ui';
import { setLevel as send, type Namespace } from './api';
import { LEVELS, levelOf, withLevel, type Level, type Wanted } from './links';
import { OverrideCard, useNamespaces } from './Overrides';
import { Preview } from './Preview';

const DURATIONS = ['15m', '30m', '1h', '4h', '8h'];

/** The policy that an override of this service falls under. */
const policyOf = ({ policies }: Namespace, service: string) => {
  const fit = (policies ?? []).filter(({ spec }) => !spec.services?.length || spec.services.includes(service));
  return fit.find(({ name }) => name === 'default') ?? fit[0];
};

const servicesOf = (namespaces: Namespace[]) => {
  const found = new Map<string, { value: string; label: string; description: string; usualLogs?: string; usualTraces?: string; service: string; namespace: Namespace }>();
  for (const namespace of namespaces) {
    for (const { name, instances, usualLogs, usualTraces } of (namespace.policies ?? []).flatMap(({ services }) => services)) {
      const value = `${namespace.id}/${name}`;
      const description = `${instances} running in ${namespace.id}`;
      found.set(value, { value, label: name, description, usualLogs, usualTraces, service: name, namespace });
    }
  }
  return [...found.values()].sort((a, b) => a.value.localeCompare(b.value));
};

const USUAL = 'as usual';

/** Empty for as usual. */
const LevelField = ({ label, level, usual, missing, maxLevel, onChange }: {
  label: string;
  level: string;
  usual?: string;
  missing: boolean;
  maxLevel: Level;
  onChange: (level: string) => void;
}) => {
  if (missing) {
    return <Field label={label} noMargin description="This service has none that Hītari can change."><></></Field>;
  }
  return (
    <Field label={label} noMargin description={usual && `Usually ${usual}.`}>
      <Stack direction="column" gap={1}>
        <RadioButtonGroup value={level.trim() ? levelOf(level) : USUAL}
          onChange={(to) => onChange(to === USUAL ? '' : withLevel(level, to as Level))}
          options={[USUAL, ...LEVELS].map((level) => ({ label: level, value: level }))}
          disabledOptions={LEVELS.slice(LEVELS.indexOf(maxLevel) + 1)} />
        {level && (
          <Input id={`hitari-${label.toLowerCase()}`} aria-label={`${label} as in RUST_LOG`} value={level} maxLength={2000}
            onChange={(event) => onChange(event.currentTarget.value)} />
        )}
      </Stack>
    </Field>
  );
};

export const LevelForm = ({ namespaces, wanted, onSet }: {
  namespaces: Namespace[];
  wanted?: Wanted;
  onSet: (namespace: string, name: string, wanted: Wanted) => void;
}) => {
  const services = servicesOf(namespaces);
  const fits = services.filter(
    ({ service, namespace }) =>
      service === wanted?.service && (!wanted.namespace || namespace.name === wanted.namespace)
  );
  // Telemetry may have another name for a cluster than the settings here.
  const inCluster = fits.filter(({ namespace }) => namespace.cluster === wanted?.cluster);
  const fitting = inCluster.length ? inCluster : fits;
  // With the same service in several namespaces, the person has to choose.
  const [value, setValue] = useState(fitting.length === 1 ? fitting[0].value : undefined);
  const neither = wanted?.logs === undefined && wanted?.traces === undefined;
  const [logs, setLogs] = useState(wanted?.logs ?? (neither ? 'debug' : ''));
  const [traces, setTraces] = useState(wanted?.traces ?? (neither ? 'debug' : ''));
  const [when, setWhen] = useState(wanted?.when ?? '');
  const [duration, setDuration] = useState<string>();
  const [reason, setReason] = useState('');
  const [error, setError] = useState<string>();
  const [sending, setSending] = useState(false);

  const chosen = services.find((service) => service.value === value);
  const policy = chosen && policyOf(chosen.namespace, chosen.service);
  const maxLevel = policy?.spec.maxLevel ?? 'trace';
  // An instance says what it usually writes. What it doesn't mention can't be changed.
  const asked = {
    logs: (chosen?.usualLogs && logs.trim()) || undefined,
    traces: (chosen?.usualTraces && traces.trim()) || undefined,
  };
  const usual = policy?.spec.duration.default ?? '30m';

  if (!services.length) {
    return <Alert severity="info" title="There is no service whose level you may set" />;
  }
  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!chosen || !policy) {
      return;
    }
    setSending(true);
    setError(undefined);
    try {
      const { name } = await send(chosen.namespace.id, {
        policyRef: { name: policy.name },
        service: chosen.service,
        ...asked,
        when: when.trim() || undefined,
        duration: duration ?? usual,
        reason: reason.trim() || undefined,
      });
      onSet(chosen.namespace.id, name, {
        service: chosen.service, namespace: chosen.namespace.name, cluster: chosen.namespace.cluster, logs, traces, when,
      });
    } catch (error) {
      setError((error as Error).message);
    }
    setSending(false);
  };
  return (
    <form onSubmit={submit}>
      <Stack direction="column" gap={2}>
        {wanted?.service && !fitting.length && (
          <Alert severity="warning" title={`No running ${wanted.service} asks Hītari for its level`}>
            It needs the Hītari library, and a policy that you may use.
          </Alert>
        )}
        <Field label="Service" noMargin>
          <Combobox id="hitari-service" options={services} value={value ?? null} placeholder="Choose a service"
            onChange={(option) => setValue(option.value)} />
        </Field>
        <LevelField label="Logs" level={logs} usual={chosen?.usualLogs} missing={!!chosen && !chosen.usualLogs}
          maxLevel={maxLevel} onChange={setLogs} />
        <LevelField label="Traces" level={traces} usual={chosen?.usualTraces} missing={!!chosen && !chosen.usualTraces}
          maxLevel={maxLevel} onChange={setTraces} />
        <Text color="secondary" variant="bodySmall">
          A level is for all modules, or for some, such as shop::prices=trace,sqlx=warn.
        </Text>
        <Field label="Only where (optional)" description="In CEL. Combine conditions with &&, || and !." noMargin>
          <Input id="hitari-when" value={when} maxLength={2000} placeholder='customer.id == "42" || order.total > 500'
            onChange={(event) => setWhen(event.currentTarget.value)} />
        </Field>
        {chosen && (asked.logs || asked.traces) && <Preview key={value} service={chosen.service} {...asked} when={when} />}
        <Field label="For" noMargin>
          <RadioButtonGroup value={duration ?? usual} onChange={setDuration}
            options={(DURATIONS.includes(usual) ? DURATIONS : [usual, ...DURATIONS]).map((value) => ({ label: value, value }))} />
        </Field>
        <Field label="Reason (optional)" noMargin>
          <Input id="hitari-reason" value={reason} maxLength={1000}
            onChange={(event) => setReason(event.currentTarget.value)} />
        </Field>
        {error && <Alert title={error} severity="error" />}
        <div>
          <Button type="submit" disabled={sending || !policy || !(asked.logs || asked.traces)}>
            Set level
          </Button>
        </div>
      </Stack>
    </form>
  );
};

/** What a link in Explore, on a panel, a log line or a span opens, without leaving it. */
export const LevelModal = ({ wanted, onDismiss }: { wanted?: Wanted; onDismiss?: () => void }) => {
  const { namespaces, error, problems, load } = useNamespaces();
  const [made, setMade] = useState<{ namespace: string; name: string }>();
  // Kept, so that a refused one can be corrected.
  const [last, setLast] = useState(wanted);
  if (error) {
    return <Alert title={error} severity="error" />;
  }
  if (!namespaces) {
    return <LoadingPlaceholder text="Looking for services" />;
  }
  if (!made) {
    return (
      <Stack direction="column" gap={2}>
        {problems.map((problem) => <Alert key={problem} title={problem} severity="warning" />)}
        <LevelForm namespaces={namespaces} wanted={last} onSet={(namespace, name, sent) => {
          setLast(sent);
          setMade({ namespace, name });
          load();
        }} />
      </Stack>
    );
  }
  const at = namespaces.find(({ id }) => id === made.namespace);
  const change = at?.overrides.find(({ name }) => name === made.name);
  return (
    <Stack direction="column" gap={2}>
      {change
        ? <OverrideCard namespace={made.namespace} change={change} mayEnd={!!at?.policies} reload={load} />
        : <p>{made.name} is not there now.</p>}
      <Stack>
        {change?.status?.phase === 'Denied' && <Button onClick={() => setMade(undefined)}>Correct it</Button>}
        <Button variant="secondary" onClick={onDismiss}>Close</Button>
      </Stack>
    </Stack>
  );
};
