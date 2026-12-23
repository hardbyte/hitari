import React, { useCallback, useEffect, useState } from 'react';
import { config } from '@grafana/runtime';
import { Alert, Button, Card, Stack, Tag, Text } from '@grafana/ui';
import { decide, end, state, type Namespace, type Override } from './api';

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
  const added = plural(status.added ?? 0, 'extra record');
  switch (status.phase) {
    case 'Active': {
      const instances = status.instances
        ? `${status.raised ?? 0} of ${plural(status.instances, 'instance')} confirmed`
        : 'Waiting for the instances';
      return `${instances}. ${added} so far. Ends in ${left(status.expiresAt!)}.`;
    }
    case 'PendingApproval':
      return 'Someone else must approve it.';
    case 'Ended':
      return `Ended ${new Date(status.endedAt!).toLocaleString()}, with ${added}.`;
    case 'Denied':
      return `Denied: ${status.message}`;
    default:
      return status.message || `Telling ${spec.service}.`;
  }
};

export const OverrideCard = ({ namespace, change, reload }: {
  namespace: string;
  change: Override;
  reload: () => void;
}) => {
  const [error, setError] = useState<string>();
  const [, tick] = useState(0);
  const { name, spec, by, mine, status = {} } = change;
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
  const isAdmin = config.bootData.user.orgRole === 'Admin';
  const attributes = Object.entries(spec.attributes ?? {});
  return (
    <Card noMargin data-testid={`override-${name}`}>
      <Card.Heading>
        {spec.service} at {spec.level}
      </Card.Heading>
      <Card.Meta>{[namespace, by, ...(spec.reason ? [spec.reason] : [])]}</Card.Meta>
      <Card.Description>
        <Stack direction="column" gap={1}>
          <Text>{says(change)}</Text>
          {error && <Alert title={error} severity="error" />}
        </Stack>
      </Card.Description>
      <Card.Tags>
        <Stack gap={0.5} wrap="wrap">
          {spec.targets?.length
            ? spec.targets.map((target) => <Tag key={target} name={target} />)
            : <Tag name="all modules" />}
          {attributes.map(([key, value]) => <Tag key={key} name={`${key}=${value}`} colorIndex={9} />)}
        </Stack>
      </Card.Tags>
      {!isOver(change) && (mine || isAdmin) && (
        <Card.Actions>
          {status.phase === 'PendingApproval' && !mine && [
            <Button key="yes" size="sm" onClick={() => act(decide(namespace, name, true))}>Approve</Button>,
            <Button key="no" size="sm" variant="destructive" onClick={() => act(decide(namespace, name, false))}>
              Deny
            </Button>,
          ]}
          {(active || mine) && (
            <Button size="sm" variant="secondary" onClick={() => act(end(namespace, name))}>End now</Button>
          )}
        </Card.Actions>
      )}
    </Card>
  );
};
