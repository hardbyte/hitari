import React, { useEffect, useState } from 'react';
import { Alert, Button, Combobox, Field, Input, LoadingPlaceholder, RadioButtonGroup, Stack, Text } from '@grafana/ui';
import { setLevel as send, type Namespace, type Override } from './api';
import { isLower, LEVELS, levelOf, ratesOf, withLevel, type Level, type Seen, type Wanted } from './links';
import { isOver, OverrideCard, useNamespaces } from './Overrides';
import { Preview } from './Preview';

const TRIAL = '30s';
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
  onSet: (namespace: string, name: string, wanted: Wanted, isTrial: boolean) => void;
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
  const maySet = !sending && !!policy && !!(asked.logs || asked.traces);

  if (!services.length) {
    return <Alert severity="info" title="There is no service whose level you may set" />;
  }
  // A trial of that would lose records for good. The preview counts them without.
  const isLoss = isLower(asked.logs ?? '', chosen?.usualLogs ?? '') || isLower(asked.traces ?? '', chosen?.usualTraces ?? '');
  const set = async (isTrial: boolean) => {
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
        duration: isTrial ? TRIAL : (duration ?? usual),
        reason: reason.trim() || undefined,
      });
      onSet(chosen.namespace.id, name, {
        service: chosen.service, namespace: chosen.namespace.name, cluster: chosen.namespace.cluster, logs, traces, when,
      }, isTrial);
    } catch (error) {
      setError((error as Error).message);
    }
    setSending(false);
  };
  return (
    <form onSubmit={(event) => {
      event.preventDefault();
      set(false);
    }}>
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
        <Stack>
          <Button type="submit" disabled={!maySet}>Set level</Button>
          {!isLoss && (
            <Button type="button" variant="secondary" disabled={!maySet} onClick={() => set(true)}>Try for 30 seconds</Button>
          )}
        </Stack>
        <Text color="secondary" variant="bodySmall">
          {isLoss
            ? 'This lowers a level, so a trial would lose records. See what it matches instead.'
            : 'A trial really writes the extra records, and shows how many there are per second.'}
        </Text>
      </Stack>
    </form>
  );
};

/** How much a trial adds, from what the instances told between two times. */
const Rates = ({ change }: { change: Override }) => {
  const [seen, setSeen] = useState<Seen[]>([]);
  const { phase, confirmed, instances, logsAdded = 0, spansAdded = 0, skipped } = change.status ?? {};
  // Each poll gives a new object, also when nothing changed.
  useEffect(() => {
    if (phase === 'Active' && instances && confirmed === instances) {
      setSeen((seen) => [...seen, { time: Date.now(), logs: logsAdded, spans: spansAdded }]);
    }
  }, [change]);
  if (phase === 'Denied') {
    return null;
  }
  const rates = ratesOf(seen);
  if (!rates) {
    return <Text>{isOver(change) ? 'The trial was too short to say how many there are per second.' : 'Counting for 30 seconds.'}</Text>;
  }
  const { logs, traces } = change.spec;
  return (
    <Stack direction="column" gap={0.5}>
      {logs && <Text>Extra records: {rates.logs}.</Text>}
      {traces && <Text>Extra spans: {rates.spans}.</Text>}
      {!!skipped && (
        <Text color="warning">
          {skipped.toLocaleString('en')} more were over the limit of an instance and not written. So there would be more than this.
        </Text>
      )}
      <Text color="secondary" variant="bodySmall">Over all instances{isOver(change) ? '' : ', so far'}. Other traffic gives another number.</Text>
    </Stack>
  );
};

/** What a link in Explore, on a panel, a log line or a span opens, without leaving it. */
export const LevelModal = ({ wanted, onDismiss }: { wanted?: Wanted; onDismiss?: () => void }) => {
  const { namespaces, error, problems, load } = useNamespaces();
  const [made, setMade] = useState<{ namespace: string; name: string; isTrial: boolean }>();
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
        <LevelForm namespaces={namespaces} wanted={last} onSet={(namespace, name, sent, isTrial) => {
          setLast(sent);
          setMade({ namespace, name, isTrial });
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
      {change && made.isTrial && <Rates change={change} />}
      <Stack>
        {change?.status?.phase === 'Denied' && <Button onClick={() => setMade(undefined)}>Correct it</Button>}
        {made.isTrial && (!change || change.status?.phase === 'Ended') && <Button onClick={() => setMade(undefined)}>Back to the form</Button>}
        <Button variant="secondary" onClick={onDismiss}>Close</Button>
      </Stack>
    </Stack>
  );
};
