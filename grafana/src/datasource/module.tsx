import React from 'react';
import {
  createDataFrame,
  DataSourceApi,
  DataSourcePlugin,
  FieldType,
  type DataQuery,
  type DataQueryRequest,
  type DataSourceInstanceSettings,
  type DataSourcePluginOptionsEditorProps,
  type QueryEditorProps,
} from '@grafana/data';
import { getTemplateSrv } from '@grafana/runtime';
import { InlineField, Input, Text } from '@grafana/ui';
import { goals, state, type Namespace } from '../api';

interface Query extends DataQuery {
  /** A regular expression of whole names. All services when empty. */
  service?: string;
}

const rows = (namespaces: Namespace[], from: number, to: number, wanted: string) => {
  const isWanted = new RegExp(`^(?:${wanted || '.*'})$`);
  return namespaces
    .flatMap(({ cluster, name, overrides }) => overrides.map((override) => ({ cluster, namespace: name, ...override })))
    .map((override) => {
      const { status = {}, created } = override;
      const end = status.endedAt ?? status.expiresAt;
      return { ...override, start: Date.parse(created), end: end ? Date.parse(end) : Date.now() };
    })
    .filter(({ spec, status, start, end }) =>
      status?.phase !== 'Denied' && isWanted.test(spec.service) && start <= to && end >= from
    );
};

class HitariDataSource extends DataSourceApi<Query> {
  // Grafana then takes the times, titles, texts and tags of the answer as annotations.
  annotations = {};

  constructor(settings: DataSourceInstanceSettings) {
    super(settings);
  }

  async query({ targets, range, scopedVars }: DataQueryRequest<Query>) {
    const { namespaces } = await state();
    const data = targets.filter(({ hide }) => !hide).map(({ refId, service }) => {
      const wanted = getTemplateSrv().replace(service, scopedVars, 'regex');
      const found = rows(namespaces, range.from.valueOf(), range.to.valueOf(), wanted);
      const field = (name: string, type: FieldType, of: (row: (typeof found)[number]) => unknown) =>
        ({ name, type, values: found.map(of) });
      return createDataFrame({
        refId,
        fields: [
          field('time', FieldType.time, ({ start }) => start),
          field('timeEnd', FieldType.time, ({ end }) => end),
          field('title', FieldType.string, ({ spec }) => `${spec.service}: ${goals(spec)}`),
          field('text', FieldType.string, ({ spec, by }) =>
            [spec.when && `Where ${spec.when}`, spec.reason, `Set by ${by}`].filter(Boolean).join('. ')),
          field('tags', FieldType.string, ({ spec }) => [spec.logs, spec.traces].filter(Boolean).join(',')),
          field('service', FieldType.string, ({ spec }) => spec.service),
          field('namespace', FieldType.string, ({ namespace }) => namespace),
          field('cluster', FieldType.string, ({ cluster }) => cluster),
          field('logs', FieldType.string, ({ spec }) => spec.logs ?? ''),
          field('traces', FieldType.string, ({ spec }) => spec.traces ?? ''),
          field('when', FieldType.string, ({ spec }) => spec.when ?? ''),
          field('by', FieldType.string, ({ by }) => by),
          field('phase', FieldType.string, ({ status }) => status?.phase ?? 'Pending'),
          field('extra records', FieldType.number, ({ status }) => status?.logsAdded ?? 0),
          field('records held back', FieldType.number, ({ status }) => status?.logsRemoved ?? 0),
          field('extra spans', FieldType.number, ({ status }) => status?.spansAdded ?? 0),
          field('spans held back', FieldType.number, ({ status }) => status?.spansRemoved ?? 0),
        ],
      });
    });
    return { data };
  }

  /** The services whose level may be set, for a variable of a dashboard. */
  async metricFindQuery() {
    const policies = (await state()).namespaces.flatMap(({ policies }) => policies ?? []);
    const names = new Set(policies.flatMap(({ services }) => services.map(({ name }) => name)));
    return [...names].sort().map((text) => ({ text }));
  }

  async testDatasource() {
    const { namespaces: { length }, problems } = await state();
    if (problems.length) {
      return { status: 'error', message: problems.map(({ message }) => message).join('. ') };
    }
    return { status: 'success', message: `You see ${length} ${length === 1 ? 'namespace' : 'namespaces'}` };
  }
}

const QueryEditor = ({ query, onChange, onRunQuery }: QueryEditorProps<HitariDataSource, Query>) => (
  <InlineField label="Service" tooltip="A name, a regular expression such as shop|stock, or a variable. All when empty.">
    <Input
      width={40}
      placeholder="All"
      defaultValue={query.service}
      onBlur={(event) => {
        onChange({ ...query, service: event.currentTarget.value });
        onRunQuery();
      }}
    />
  </InlineField>
);

const ConfigEditor = (_: DataSourcePluginOptionsEditorProps) => (
  <Text>There is nothing to set. It uses the Hītari app, which must be enabled.</Text>
);

export const plugin = new DataSourcePlugin(HitariDataSource).setQueryEditor(QueryEditor).setConfigEditor(ConfigEditor);
