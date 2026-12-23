import React, { useState } from 'react';
import { AppPlugin, PluginExtensionPoints, type PluginExtensionPanelContext, type PluginExtensionResourceAttributesContext } from '@grafana/data';
import { config, locationService, PluginPage } from '@grafana/runtime';
import { Alert, Button, LoadingPlaceholder, Modal, Stack, Text } from '@grafana/ui';
import { attributesOf, moduleOf, serviceOf, serviceOfQueries, wantedOf, type Wanted } from './links';
import { isOver, OverrideCard, useNamespaces } from './Overrides';
import { RaiseForm, RaiseModal } from './Raise';

const mayAsk = () => ['Editor', 'Admin'].includes(config.bootData.user.orgRole);

const Page = () => {
  const { namespaces, error, problems, load } = useNamespaces();
  // Alerts, dashboards and people can link to a form that is filled in.
  const [wanted] = useState(() => wantedOf(locationService.getLocation().search));
  const [asking, setAsking] = useState(!!wanted && mayAsk());
  const all = (namespaces ?? []).flatMap(({ id, overrides }) => overrides.map((change) => ({ namespace: id, change })));
  const now = all.filter(({ change }) => !isOver(change));
  const past = all
    .filter(({ change }) => isOver(change))
    .sort((a, b) => Date.parse(b.change.status!.endedAt!) - Date.parse(a.change.status!.endedAt!))
    .slice(0, 10);
  const mayRaise = namespaces?.some(({ policies }) => policies);
  const cards = (some: typeof all) =>
    some.map(({ namespace, change }) => (
      <OverrideCard key={`${namespace}/${change.name}`} namespace={namespace} change={change} reload={load} />
    ));
  return (
    <PluginPage
      subTitle="Turn the logs and traces of a running service up for a while."
      actions={mayRaise && <Button icon="plus" onClick={() => setAsking(true)}>Raise detail</Button>}
    >
      <Stack direction="column" gap={2}>
        {error && <Alert title={error} severity="error" />}
        {problems.map((problem) => <Alert key={problem} title={problem} severity="warning" />)}
        {!namespaces && !error && <LoadingPlaceholder text="Loading" />}
        {namespaces && !now.length && <Text color="secondary">Nothing is raised.</Text>}
        {cards(now)}
        {!!past.length && <Text element="h3">Before</Text>}
        {cards(past)}
      </Stack>
      {namespaces && (
        <Modal title="Raise detail" isOpen={asking} onDismiss={() => setAsking(false)}>
          <RaiseForm namespaces={namespaces} wanted={wanted} onRaised={() => {
            setAsking(false);
            load();
          }} />
        </Modal>
      )}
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
        title: 'Raise detail',
        body: ({ onDismiss }) => <RaiseModal wanted={wanted} onDismiss={onDismiss} />,
      });
    },
  });

addLink<PluginExtensionPanelContext>({
  title: 'Raise detail',
  description: 'Turn the logs and traces of this service up for a while',
  targets: [PluginExtensionPoints.ExploreToolbarAction, PluginExtensionPoints.DashboardPanelMenu],
  of: ({ targets }) => {
    const service = serviceOfQueries(targets);
    return service ? { wanted: { service } } : undefined;
  },
});

addLink({
  title: 'Raise detail of a service',
  description: 'Turn the logs and traces of a service up for a while',
  targets: PluginExtensionPoints.CommandPalette,
  of: () => ({}),
});

// Grafana shows a link beside the attribute that is its category.
const beside = [PluginExtensionPoints.LogsViewResourceAttributes, PluginExtensionPoints.TraceViewResourceAttributes];

addLink<PluginExtensionResourceAttributesContext>({
  title: 'Raise detail of this service',
  description: 'Turn the logs and traces of this service up for a while',
  targets: beside,
  of: ({ attributes }) => {
    const found = serviceOf(attributes);
    return found && { wanted: found, title: `Raise detail of ${found.service}`, category: found.beside };
  },
});

addLink<PluginExtensionResourceAttributesContext>({
  title: 'Raise detail of this module',
  description: 'Turn the logs and traces of this module up for a while',
  targets: beside,
  of: ({ attributes, spanAttributes }) => {
    const service = serviceOf(attributes);
    const module = moduleOf(attributes, spanAttributes);
    return service && module && {
      wanted: { ...service, targets: [module.target] },
      title: `Raise detail of ${module.target}`,
      category: module.beside,
    };
  },
});

// A link is beside one attribute, so each of the first few of a span needs its own.
for (let i = 0; i < 8; i++) {
  addLink<PluginExtensionResourceAttributesContext>({
    title: 'Raise detail where this is so',
    description: 'Turn the logs and traces with this attribute up for a while',
    targets: PluginExtensionPoints.TraceViewResourceAttributes,
    of: ({ attributes, spanAttributes }) => {
      const service = serviceOf(attributes);
      const attribute = attributesOf(spanAttributes)[i];
      return service && attribute && {
        wanted: { ...service, attributes: Object.fromEntries([attribute]) },
        title: `Raise detail where ${attribute.join('=')}`,
        category: attribute[0],
      };
    },
  });
}

export { plugin };
