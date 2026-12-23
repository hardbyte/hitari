import React, { useEffect, useMemo, useState } from 'react';
import { firstValueFrom } from 'rxjs';
import { config, getBackendSrv, getDataSourceSrv } from '@grafana/runtime';
import { Alert, Button, Combobox, Field, LoadingPlaceholder, Stack, Text, TextLink } from '@grafana/ui';
import { itemsOf, judgeOf, resultOf, type Item, type Judge, type Line, type Result, type Trace } from './preview';

/** How much to look at. Each trace is a request to Tempo. */
const MOST_LINES = 200;
const MOST_TRACES = 30;
const AT_ONCE = 6;
/** In milliseconds. A quiet service has nothing in the first. */
const PERIODS = [3_600_000, 86_400_000];

const get = async <T,>(url: string, params?: Record<string, string | number>): Promise<T> => {
  const answer = await firstValueFrom(getBackendSrv().fetch<T>({ url, params, showErrorAlert: false }));
  return answer.data;
};

// It is loaded once, by the first who asks.
let loaded: Promise<Judge> | undefined;
const loadJudge = async () => {
  const answer = await fetch(`${config.appSubUrl}/public/plugins/hardbyte-hitari-app/preview.wasm`);
  if (!answer.ok) {
    throw new Error(`The rules of Hītari can't be loaded: ${answer.statusText}`);
  }
  return judgeOf(await answer.arrayBuffer());
};
const judgeLoaded = () => {
  loaded ??= loadJudge().catch((error) => {
    loaded = undefined;
    throw error;
  });
  return loaded;
};

const at = (uid: string) => `/api/datasources/proxy/uid/${encodeURIComponent(uid)}`;

const logQuery = (service: string) => `{service_name=${JSON.stringify(service)}}`;

const linesOf = async (loki: string, service: string, period: number): Promise<Line[]> => {
  type Answer = { data: { result: Array<{ stream: Record<string, string>; values: Array<[string, string]> }> } };
  const { data } = await get<Answer>(`${at(loki)}/loki/api/v1/query_range`, {
    query: logQuery(service),
    limit: MOST_LINES,
    since: `${period / 1000}s`,
  });
  return data.result.flatMap(({ stream, values }) => values.map(([time, text]) => ({ time, text, labels: stream })));
};

const recentTraces = async (tempo: string, service: string, period: number) => {
  const { traces } = await get<{ traces?: Array<{ traceID: string }> }>(`${at(tempo)}/api/search`, {
    q: `{resource.service.name=${JSON.stringify(service)}}`,
    limit: MOST_TRACES,
    start: Math.floor((Date.now() - period) / 1000),
    end: Math.ceil(Date.now() / 1000),
  });
  // Tempo leaves out zeros at the start.
  return (traces ?? []).map(({ traceID }) => traceID.padStart(32, '0'));
};

const traceOf = async (tempo: string, id: string) => {
  try {
    return await get<Trace>(`${at(tempo)}/api/traces/${id}`);
  } catch (error) {
    // Not every trace is kept.
    if ((error as { status?: number }).status === 404) {
      return undefined;
    }
    throw error;
  }
};

const look = async (service: string, loki: string | undefined, tempo: string | undefined, period: number) => {
  const [lines, recent] = await Promise.all([
    loki ? linesOf(loki, service, period) : [],
    tempo ? recentTraces(tempo, service, period) : [],
  ]);
  const ofLines = [...new Set(lines.map(({ labels }) => labels.trace_id).filter(Boolean))];
  // Both kinds have a part, however many there are of the other.
  const mixed = Array.from({ length: MOST_TRACES }, (_, i) => [recent[i], ofLines[i]]).flat().filter(Boolean);
  const ids = [...new Set(mixed)].slice(0, MOST_TRACES);
  const traces = new Map<string, Trace | undefined>();
  while (tempo && ids.length) {
    await Promise.all(ids.splice(0, AT_ONCE).map(async (id) => traces.set(id, await traceOf(tempo, id))));
  }
  // Without Tempo, nothing says what is around a record.
  if (!tempo) {
    ofLines.forEach((id) => traces.set(id, undefined));
  }
  return { ...itemsOf(service, lines, traces), period };
};

type Stored = Awaited<ReturnType<typeof look>>;

const lookFurther = async (service: string, loki?: string, tempo?: string) => {
  let stored: Stored | undefined;
  for (const period of PERIODS) {
    stored = await look(service, loki, tempo, period);
    if (stored.logs.length || stored.traces.length) {
      break;
    }
  }
  return stored!;
};

const messageOf = (error: unknown) => {
  const { data, message, statusText } = error as { data?: { message?: string }; message?: string; statusText?: string };
  return data?.message || message || statusText || 'Grafana does not answer';
};

const linkTo = (uid: string, query: object, time: number) => {
  const range = { from: String(Math.floor(time) - 60_000), to: String(Math.ceil(time) + 60_000) };
  const panes = { a: { datasource: uid, queries: [{ refId: 'A', datasource: { uid }, ...query }], range } };
  return `${config.appSubUrl}/explore?schemaVersion=1&panes=${encodeURIComponent(JSON.stringify(panes))}`;
};

const percent = (part: number, all: number) => {
  const share = (100 * part) / all;
  return share > 0 && share < 1 ? 'less than 1%' : `${Math.round(share)}%`;
};

const Counted = ({ label, noun, result, unleveled, link }: {
  label: string;
  /** For one, and for several. */
  noun: [string, string];
  result: Result;
  /** That the stored ones don't say whether a lower level would stop them. */
  unleveled: boolean;
  link: (item: Item) => string | undefined;
}) => {
  const { all, counts, examples, missing } = result;
  const { holds, heldBack, inside, other, unknown } = counts;
  const some = (count: number) => `${count} ${noun[Number(count !== 1)]}`;
  const matches = holds + heldBack;
  if (!all) {
    return <Text>{label}: there are none stored for this service.</Text>;
  }
  const isUnknown = unknown > 0 && !matches;
  return (
    <Stack direction="column" gap={0.5}>
      <Text>
        {label}: {isUnknown ? `not known for ${unknown} of the last ${some(all)}` : `${matches} of the last ${some(all)} match, ${percent(matches, all)}`}.
        {!isUnknown && !!unknown && ` For ${unknown} it isn't known.`}
        {!!unknown && !Object.keys(missing).length && ' Tempo has no trace that shows what is around them.'}
        {!!heldBack && ` ${heldBack} would not be written.`}
        {!!other && ` ${other} ${other === 1 ? 'is' : 'are'} from other modules.`}
      </Text>
      {!!heldBack || !matches || !unleveled || (
        <Text color="secondary" variant="bodySmall">These don't say their level, so it isn't known which would not be written.</Text>
      )}
      {!!inside && (
        <Text color="secondary" variant="bodySmall">
          {some(inside)} {inside === 1 ? 'has' : 'have'} this {inside === 1 ? 'itself' : 'themselves'}. The condition is about what is inside of {inside === 1 ? 'it' : 'them'}.
        </Text>
      )}
      {Object.entries(missing).map(([name, other]) => (
        <Text key={name} color="warning" variant="bodySmall">
          {other
            ? `The service calls ${name} ${other}, so write that.`
            : `None of these has ${name}. The service may still have it on something that isn't stored.`}
        </Text>
      ))}
      {examples.map((item, i) => {
        const href = link(item);
        const title = item.title.length > 90 ? `${item.title.slice(0, 90)}…` : item.title || '(no text)';
        return (
          <Text key={i} variant="bodySmall" color="secondary">
            {new Date(item.time).toLocaleTimeString()} {item.level?.toLowerCase()} {item.target}{' '}
            {href ? <TextLink href={href} external inline variant="bodySmall">{title}</TextLink> : title}
          </Text>
        );
      })}
    </Stack>
  );
};

// The list always has Grafana's own source too.
const sourcesOf = (type: string) =>
  getDataSourceSrv().getList({ type }).filter((source) => source.type === type).map(({ uid, name, isDefault }) => ({ value: uid, label: name, isDefault }));

const Source = ({ label, sources, value, onChange }: {
  label: string;
  sources: ReturnType<typeof sourcesOf>;
  value?: string;
  onChange: (uid: string) => void;
}) =>
  sources.length > 1 ? (
    <Field label={label} noMargin>
      <Combobox options={sources} value={value ?? null} width={30} onChange={(option) => onChange(option.value)} />
    </Field>
  ) : null;

/** What the condition is about in what is stored already. It asks for nothing until a person does. */
export const Preview = ({ service, logs, traces, when }: { service: string; logs?: string; traces?: string; when: string }) => {
  const [lokis, tempos] = useMemo(() => [sourcesOf('loki'), sourcesOf('tempo')], []);
  const firstOf = (sources: typeof lokis) => (sources.find(({ isDefault }) => isDefault) ?? sources[0])?.value;
  const [loki, setLoki] = useState(firstOf(lokis));
  const [tempo, setTempo] = useState(firstOf(tempos));
  const [isOpen, setOpen] = useState(false);
  const [found, setFound] = useState<{ stored: Stored; judge: Judge }>();
  const [error, setError] = useState<string>();

  useEffect(() => {
    if (!isOpen) {
      return;
    }
    let isCurrent = true;
    setFound(undefined);
    setError(undefined);
    Promise.all([lookFurther(service, loki, tempo), judgeLoaded()]).then(
      ([stored, judge]) => isCurrent && setFound({ stored, judge }),
      (error) => isCurrent && setError(messageOf(error))
    );
    return () => {
      isCurrent = false;
    };
  }, [isOpen, service, loki, tempo]);

  // What was fetched is judged again with each change of the form.
  const { results, wrong } = useMemo(() => {
    if (!found) {
      return {};
    }
    try {
      const { judge, stored } = found;
      const of = (levels: string | undefined, items: Item[]) => (levels ? resultOf(judge, items, levels, when) : undefined);
      return { results: { logs: of(logs, stored.logs), traces: of(traces, stored.traces) } };
    } catch (error) {
      return { wrong: messageOf(error) };
    }
  }, [found, logs, traces, when]);

  if (!loki && !tempo) {
    return null;
  }
  if (!isOpen) {
    return (
      <div>
        <Button type="button" variant="secondary" icon="eye" onClick={() => setOpen(true)}>See what it matches</Button>
      </div>
    );
  }
  const traceLink = ({ traceId, time }: Item) => (tempo && traceId ? linkTo(tempo, { queryType: 'traceql', query: traceId }, time) : undefined);
  const logLink = (item: Item) =>
    loki && item.spanId ? linkTo(loki, { expr: `${logQuery(service)} | span_id=${JSON.stringify(item.spanId)}` }, item.time) : traceLink(item);
  const hours = found && found.stored.period / 3_600_000;
  return (
    <Stack direction="column" gap={1}>
      <Text element="h5">In what is stored already</Text>
      <Stack>
        <Source label="Logs from" sources={lokis} value={loki} onChange={setLoki} />
        <Source label="Traces from" sources={tempos} value={tempo} onChange={setTempo} />
      </Stack>
      {error && <Alert title={error} severity="warning" />}
      {!found && !error && <LoadingPlaceholder text="Looking at recent logs and traces" />}
      {wrong && <Text color="warning">{wrong}</Text>}
      {results?.logs && <Counted label="Logs" noun={['record', 'records']} result={results.logs} unleveled={false} link={logLink} />}
      {results?.traces && (
        <Counted label="Traces" noun={['span', 'spans']} result={results.traces} link={traceLink}
          unleveled={!/debug|trace/.test(traces!) && !found!.stored.traces.some(({ level }) => level)} />
      )}
      {results && (
        <Text color="secondary" variant="bodySmall">
          From the last {hours === 1 ? 'hour' : `${hours} hours`}. Records that are too detailed for the usual level are not
          stored, so this can't say how many more there will be. An attribute that a span gets late counts from its start
          here, and not in the service.
        </Text>
      )}
    </Stack>
  );
};
