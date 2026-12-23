import React, { useCallback, useEffect, useState } from 'react';
import { Alert, Button, Card, Stack, Text } from '@grafana/ui';
import { end, goals, state, type Namespace, type Override } from './api';

const EVERY = 3000;

/** The overrides that the person may see, everywhere. The list stays up to date. */
export const useNamespaces = () => {
  const [namespaces, setNamespaces] = useState<Namespace[]>();
  const [error, setError] = useState<string>();
  const [problems, setProblems] = useState<string[]>([]);
  const load = useCallback(async () => {
    try {
      const { namespaces, problems } = await state();
      setNamespaces(namespaces);
      setProblems(problems.map(({ message }) => message));
      setError(undefined);
    } catch (error) {
      setError((error as Error).message);
    }
  }, []);
  useEffect(() => {
    load();
    const timer = setInterval(() => document.hidden || load(), EVERY);
    return () => clearInterval(timer);
  }, [load]);
  return { namespaces, error, problems, load };
};

export const isOver = ({ status }: Override) => status?.phase === 'Ended' || status?.phase === 'Denied';

const plural = (count: number, one: string) => `${count.toLocaleString()} ${count === 1 ? one : `${one}s`}`;

const left = (until: string) => {
  const seconds = Math.max(0, Math.floor((Date.parse(until) - Date.now()) / 1000));
  const [hours, minutes] = [Math.floor(seconds / 3600), Math.floor((seconds % 3600) / 60)];
  return hours ? `${hours}h ${minutes}m` : minutes ? `${minutes}m ${seconds % 60}s` : `${seconds}s`;
};

const says = ({ status = {}, spec }: Override) => {
  const counts = [
    [status.logsAdded, 'extra record', ''], [status.logsRemoved, 'record', ' held back'],
    [status.spansAdded, 'extra span', ''], [status.spansRemoved, 'span', ' held back'],
  ] as const;
  const did = counts.flatMap(([count, one, end]) => (count ? [plural(count, one) + end] : [])).join(', ') || 'Nothing changed';
  switch (status.phase) {
    case 'Active': {
      const instances = status.instances
        ? `${status.confirmed ?? 0} of ${plural(status.instances, 'instance')} confirmed`
        : 'Waiting for the instances';
      const problem = status.problem ? ` ${status.problem}.` : '';
      return `${instances}.${problem} ${did} so far. Ends in ${left(status.expiresAt!)}.`;
    }
    case 'Ended':
      return `Ended ${spec.endedBy ? `early by ${spec.endedBy}, ` : ''}${new Date(status.endedAt!).toLocaleString()}. ${did}.`;
    case 'Denied':
      return `Denied: ${status.message}`;
    default:
      return status.message || `Telling ${spec.service}.`;
  }
};

export const OverrideCard = ({ namespace, change, mayEnd, reload }: {
  namespace: string;
  change: Override;
  mayEnd: boolean;
  reload: () => void;
}) => {
  const [error, setError] = useState<string>();
  const [, tick] = useState(0);
  const { name, spec, by, status = {} } = change;
  const active = status.phase === 'Active';
  useEffect(() => {
    const timer = active ? setInterval(() => tick((n) => n + 1), 1000) : undefined;
    return () => clearInterval(timer);
  }, [active]);

  const act = async (work: Promise<unknown>) => {
    try {
      await work;
      setError(undefined);
    } catch (error) {
      setError((error as Error).message);
    }
    reload();
  };
  return (
    <Card noMargin data-testid={`override-${name}`}>
      <Card.Heading>
        {spec.service}: {goals(spec)}
      </Card.Heading>
      <Card.Meta>{[namespace, by, ...(spec.reason ? [spec.reason] : [])]}</Card.Meta>
      <Card.Description>
        <Stack direction="column" gap={1}>
          {spec.when && <Text>Only where <Text variant="code">{spec.when}</Text></Text>}
          <Text>{says(change)}</Text>
          {error && <Alert title={error} severity="error" />}
        </Stack>
      </Card.Description>
      {mayEnd && !isOver(change) && (
        <Card.Actions>
          <Button size="sm" variant="secondary" onClick={() => act(end(namespace, name))}>End now</Button>
        </Card.Actions>
      )}
    </Card>
  );
};
