/** What to fill the form in with. */
export interface Wanted {
  service: string;
  namespace?: string;
  cluster?: string;
  targets?: string[];
  attributes?: Record<string, string>;
}

type Values = Record<string, string[]>;

// Loki writes the dots of OpenTelemetry's names as underscores.
const SERVICE = ['service.name', 'service_name'];
const NAMESPACE = ['k8s.namespace.name', 'k8s_namespace_name'];
const CLUSTER = ['k8s.cluster.name', 'k8s_cluster_name'];
const MODULE = ['code.module.name', 'code_module_name', 'code.namespace', 'code_namespace', 'target', 'scope_name'];

const first = (values: Values, names: string[]) => names.find((name) => values[name]?.[0]);

export const serviceOf = (attributes: Values): (Wanted & { beside: string }) | undefined => {
  const beside = first(attributes, SERVICE);
  if (!beside) {
    return undefined;
  }
  const value = (names: string[]) => attributes[first(attributes, names) ?? '']?.[0];
  return { beside, service: attributes[beside][0], namespace: value(NAMESPACE), cluster: value(CLUSTER) };
};

export const moduleOf = (attributes: Values, spanAttributes: Values = {}) => {
  const all = { ...attributes, ...spanAttributes };
  const beside = first(all, MODULE);
  // Rust's modules are the only ones with these colons, or have no separator at all.
  return beside && /^\w+(::\w+)*$/.test(all[beside][0]) ? { beside, target: all[beside][0] } : undefined;
};

// What the libraries write themselves. It says nothing about whose request it was.
const TECHNICAL =
  /^(code|thread|otel|telemetry|service|k8s|host|process|network|server|client|url|http|rpc|db|messaging|user_agent|exception|error|span|library|status)([._]|$)|^(busy_ns|idle_ns|target|level|kind|statusMessage)$/;

const isId = (name: string) => /(^|[._])id$/.test(name);

/** The attributes of a span that an override could ask for, the ids first. */
export const attributesOf = (spanAttributes: Values = {}): Array<[string, string]> =>
  Object.entries(spanAttributes)
    .filter(([name, [value]]) => !TECHNICAL.test(name) && value !== undefined && String(value) !== '')
    .map(([name, [value]]): [string, string] => [name, String(value)])
    .sort(([a], [b]) => Number(isId(b)) - Number(isId(a)) || a.localeCompare(b));

/** The service that a LogQL or TraceQL query asks for, if it names exactly one. */
export const serviceOfQueries = (queries: ReadonlyArray<object> = []): string | undefined => {
  const found = new Set<string>();
  for (const query of queries) {
    const { expr, query: text } = query as { expr?: unknown; query?: unknown };
    for (const written of [expr, text]) {
      if (typeof written === 'string') {
        for (const [, name] of written.matchAll(/\bservice[._]name\s*=\s*["`]([^"`$]+)["`]/g)) {
          found.add(name);
        }
      }
    }
  }
  return found.size === 1 ? [...found][0] : undefined;
};

/** What a link to Hītari's page asks for, such as `?service=shop&target=shop::prices&where=customer.id=42`. */
export const wantedOf = (search: string): Wanted | undefined => {
  const params = new URLSearchParams(search);
  const service = params.get('service');
  if (!service) {
    return undefined;
  }
  const pairs = params.getAll('where').filter((pair) => pair.indexOf('=') > 0);
  return {
    service,
    namespace: params.get('namespace') ?? undefined,
    cluster: params.get('cluster') ?? undefined,
    targets: params.getAll('target'),
    attributes: Object.fromEntries(pairs.map((pair) => [pair.slice(0, pair.indexOf('=')), pair.slice(pair.indexOf('=') + 1)])),
  };
};
