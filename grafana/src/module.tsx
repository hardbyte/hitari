import React, { useState } from 'react';
import { AppPlugin, PluginExtensionPoints, type PluginExtensionPanelContext, type PluginExtensionResourceAttributesContext } from '@grafana/data';
import { config, locationService, PluginPage } from '@grafana/runtime';
import { Alert, Button, LoadingPlaceholder, Modal, Stack, Text } from '@grafana/ui';
import { attributesOf, levelsFor, moduleOf, serviceOf, serviceOfQueries, wantedOf, whenIs, type Wanted } from './links';
import { isOver, OverrideCard, useNamespaces } from './Overrides';
import { LevelModal } from './SetLevel';

const mayAsk = () => ['Editor', 'Admin'].includes(config.bootData.user.orgRole);

const Page = () => {
  const { namespaces, error, problems, load } = useNamespaces();
  // Alerts, dashboards and people can link to a form that is filled in.
  const [wanted] = useState(() => wantedOf(locationService.getLocation().search));
  const [asking, setAsking] = useState(!!wanted && mayAsk());
  const all = (namespaces ?? []).flatMap(({ id, policies, overrides }) =>
    overrides.map((change) => ({ namespace: id, mayEnd: !!policies, change })));
  const now = all.filter(({ change }) => !isOver(change));
  const past = all
    .filter(({ change }) => isOver(change))
    .sort((a, b) => Date.parse(b.change.status!.endedAt!) - Date.parse(a.change.status!.endedAt!))
    .slice(0, 10);
  const close = () => {
    setAsking(false);
    load();
  };
  const maySet = namespaces?.some(({ policies }) => policies);
  const cards = (some: typeof all) =>
    some.map(({ namespace, mayEnd, change }) => (
      <OverrideCard key={`${namespace}/${change.name}`} namespace={namespace} change={change} mayEnd={mayEnd} reload={load} />
    ));
  return (
    <PluginPage
      subTitle="Set the log and trace levels of a running service for a while."
      actions={maySet && <Button icon="plus" onClick={() => setAsking(true)}>Set level</Button>}
    >
      <Stack direction="column" gap={2}>
        {error && <Alert title={error} severity="error" />}
        {problems.map((problem) => <Alert key={problem} title={problem} severity="warning" />)}
        {!namespaces && !error && <LoadingPlaceholder text="Loading" />}
        {namespaces && !now.length && <Text color="secondary">No level is changed.</Text>}
        {cards(now)}
        {!!past.length && <Text element="h3">Before</Text>}
        {cards(past)}
      </Stack>
      <Modal title="Set level" isOpen={asking} onDismiss={close}>
        <LevelModal wanted={wanted} onDismiss={close} />
      </Modal>
    </PluginPage>
  );
};

const plugin = new AppPlugin().setRootPage(Page);

interface Link<Context extends object> {
  title: string;
  description: string;
  targets: string | string[];
  /** What the form starts with, and the attribute to show the link beside. No link when undefined. */
  of: (context: Context) => { wanted?: Wanted; title?: string; category?: string } | undefined;
}

const addLink = <Context extends object>({ of, ...link }: Link<Context>) =>
  plugin.addLink<Context>({
    ...link,
    configure: (context) => {
      const found = mayAsk() ? of(context ?? ({} as Context)) : undefined;
      return found && { icon: 'search-plus', title: found.title ?? link.title, category: found.category };
    },
    onClick: (_, { context, openModal }) => {
      const wanted = of(context ?? ({} as Context))?.wanted;
      openModal({
        title: 'Set level',
        body: ({ onDismiss }) => <LevelModal wanted={wanted} onDismiss={onDismiss} />,
      });
    },
  });

addLink<PluginExtensionPanelContext>({
  title: 'Set level',
  description: 'Set the log and trace level of this service for a while',
  targets: [PluginExtensionPoints.ExploreToolbarAction, PluginExtensionPoints.DashboardPanelMenu],
  of: ({ targets }) => {
    const service = serviceOfQueries(targets);
    const isLogs = !!targets?.every((query) => 'expr' in query);
    return service ? { wanted: { service, ...levelsFor(isLogs, 'debug') } } : undefined;
  },
});

addLink({
  title: 'Set level of a service',
  description: 'Set the log and trace level of a service for a while',
  targets: PluginExtensionPoints.CommandPalette,
  of: () => ({}),
});

// Grafana shows a link beside the attribute that is its category.
const beside = [PluginExtensionPoints.LogsViewResourceAttributes, PluginExtensionPoints.TraceViewResourceAttributes];

addLink<PluginExtensionResourceAttributesContext>({
  title: 'Set level of this service',
  description: 'Set the log and trace level of this service for a while',
  targets: beside,
  of: ({ attributes, spanAttributes }) => {
    const found = serviceOf(attributes);
    return found && { wanted: { ...found, ...levelsFor(!spanAttributes, 'debug') }, title: `Set level of ${found.service}`, category: found.beside };
  },
});

addLink<PluginExtensionResourceAttributesContext>({
  title: 'Set level of this module',
  description: 'Set the log and trace level of this module for a while',
  targets: beside,
  of: ({ attributes, spanAttributes }) => {
    const service = serviceOf(attributes);
    const module = moduleOf(attributes, spanAttributes);
    return service && module && {
      wanted: { ...service, ...levelsFor(!spanAttributes, `${module.target}=debug`) },
      title: `Set level of ${module.target}`,
      category: module.beside,
    };
  },
});

// A link is beside one attribute, so each of the first few of a span needs its own.
for (let i = 0; i < 8; i++) {
  addLink<PluginExtensionResourceAttributesContext>({
    title: 'Set level where this is so',
    description: 'Set the level of logs and traces with this attribute for a while',
    targets: PluginExtensionPoints.TraceViewResourceAttributes,
    of: ({ attributes, spanAttributes }) => {
      const service = serviceOf(attributes);
      const attribute = attributesOf(spanAttributes)[i];
      return service && attribute && {
        wanted: { ...service, when: whenIs(...attribute) },
        title: `Set level where ${attribute.join('=')}`,
        category: attribute[0],
      };
    },
  });
}

export { plugin };
