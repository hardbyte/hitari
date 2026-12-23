import React, { useState } from 'react';
import { Alert, Button, Combobox, Field, Input, LoadingPlaceholder, RadioButtonGroup, Stack, TagsInput } from '@grafana/ui';
import { raise, type Level, type Namespace } from './api';
import type { Wanted } from './links';
import { OverrideCard, useNamespaces } from './Overrides';

const LEVELS: Level[] = ['warn', 'info', 'debug', 'trace'];
const DURATIONS = ['15m', '30m', '1h', '4h', '8h'];

/** The policy that an override of this service falls under. */
const policyOf = ({ policies }: Namespace, service: string) => {
  const fit = (policies ?? []).filter(({ spec }) => !spec.services?.length || spec.services.includes(service));
  return fit.find(({ name }) => name === 'default') ?? fit[0];
};

const servicesOf = (namespaces: Namespace[]) => {
  const found = new Map<string, { value: string; label: string; description: string; service: string; namespace: Namespace }>();
  for (const namespace of namespaces) {
    for (const { name, instances } of (namespace.policies ?? []).flatMap(({ services }) => services)) {
      const value = `${namespace.id}/${name}`;
      const description = `${instances} running in ${namespace.id}`;
      found.set(value, { value, label: name, description, service: name, namespace });
    }
  }
  return [...found.values()].sort((a, b) => a.value.localeCompare(b.value));
};

export const RaiseForm = ({ namespaces, wanted, onRaised }: {
  namespaces: Namespace[];
  wanted?: Wanted;
  onRaised: (namespace: string, name: string) => void;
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
  const [level, setLevel] = useState<Level>('debug');
  const [targets, setTargets] = useState(wanted?.targets ?? []);
  const [where, setWhere] = useState(
    Object.entries(wanted?.attributes ?? {}).map(([name, value]) => `${name}=${value}`)
  );
  const [duration, setDuration] = useState<string>();
  const [reason, setReason] = useState('');
  const [error, setError] = useState<string>();
  const [sending, setSending] = useState(false);

  const chosen = services.find((service) => service.value === value);
  const policy = chosen && policyOf(chosen.namespace, chosen.service);
  const most = LEVELS.indexOf(policy?.spec.maxLevel ?? 'trace');
  const needsApproval = policy?.spec.approval.mode === 'Required';
  const allowed = LEVELS[Math.min(LEVELS.indexOf(level), most)];
  const usual = policy?.spec.duration.default ?? '30m';
  const badWhere = where.find((pair) => !/^[^=]+=.+$/.test(pair));

  if (!services.length) {
    return <Alert severity="info" title="There is no service that you may raise" />;
  }
  const send = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!chosen || !policy) {
      return;
    }
    setSending(true);
    setError(undefined);
    try {
      const { name } = await raise(chosen.namespace.id, {
        policyRef: { name: policy.name },
        service: chosen.service,
        level: allowed,
        targets,
        attributes: Object.fromEntries(
          where.map((pair) => [pair.slice(0, pair.indexOf('=')), pair.slice(pair.indexOf('=') + 1)])
        ),
        duration: duration ?? usual,
        reason: reason.trim(),
      });
      onRaised(chosen.namespace.id, name);
    } catch (error) {
      setError((error as Error).message);
    }
    setSending(false);
  };
  return (
    <form onSubmit={send}>
      <Stack direction="column" gap={2}>
        {wanted?.service && !fitting.length && (
          <Alert severity="warning" title={`No running ${wanted.service} asks Hītari what to raise`}>
            It needs the Hītari library, and a policy that you may use.
          </Alert>
        )}
        <Field label="Service" noMargin>
          <Combobox id="hitari-service" options={services} value={value ?? null} placeholder="Choose a service"
            onChange={(option) => setValue(option.value)} />
        </Field>
        <Field label="Level" noMargin>
          <RadioButtonGroup value={allowed} onChange={setLevel}
            options={LEVELS.map((level) => ({ label: level, value: level }))} disabledOptions={LEVELS.slice(most + 1)} />
        </Field>
        <Field label="Modules" description="Such as shop::prices. All of them when empty." noMargin>
          <TagsInput id="hitari-targets" tags={targets} onChange={setTargets} placeholder="Type a module and press Enter" addOnBlur />
        </Field>
        <Field label="Only where" description="Such as customer.id=42. Requests without it stay as they are." noMargin
          invalid={!!badWhere} error={`${badWhere} is not a name=value`}>
          <TagsInput id="hitari-where" tags={where} onChange={setWhere} placeholder="Type name=value and press Enter" addOnBlur />
        </Field>
        <Field label="For" noMargin>
          <RadioButtonGroup value={duration ?? usual} onChange={setDuration}
            options={(DURATIONS.includes(usual) ? DURATIONS : [usual, ...DURATIONS]).map((value) => ({ label: value, value }))} />
        </Field>
        <Field label="Reason" noMargin>
          <Input id="hitari-reason" value={reason} maxLength={1000} placeholder="Customer 42 sees wrong prices"
            onChange={(event) => setReason(event.currentTarget.value)} />
        </Field>
        {error && <Alert title={error} severity="error" />}
        <div>
          <Button type="submit" disabled={sending || !policy || !reason.trim() || !!badWhere}>
            {needsApproval ? 'Ask to raise' : 'Raise'} {chosen?.service}
          </Button>
        </div>
      </Stack>
    </form>
  );
};

/** What a link in Explore, on a panel, a log line or a span opens, without leaving it. */
export const RaiseModal = ({ wanted, onDismiss }: { wanted?: Wanted; onDismiss?: () => void }) => {
  const { namespaces, error, problems, load } = useNamespaces();
  const [made, setMade] = useState<{ namespace: string; name: string }>();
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
        <RaiseForm namespaces={namespaces} wanted={wanted} onRaised={(namespace, name) => {
          setMade({ namespace, name });
          load();
        }} />
      </Stack>
    );
  }
  const change = namespaces
    .find(({ id }) => id === made.namespace)
    ?.overrides.find(({ name }) => name === made.name);
  return (
    <Stack direction="column" gap={2}>
      {change
        ? <OverrideCard namespace={made.namespace} change={change} reload={load} />
        : <p>{made.name} is not there now.</p>}
      <div><Button variant="secondary" onClick={onDismiss}>Close</Button></div>
    </Stack>
  );
};
