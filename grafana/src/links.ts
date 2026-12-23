/** What to fill the form in with. */
export interface Wanted {
  service: string;
  namespace?: string;
  cluster?: string;
  /** As in `RUST_LOG`, such as `shop::prices=debug`. Both are `debug` when neither is given. */
  logs?: string;
  traces?: string;
  /** In CEL, such as `customer.id == "42"`. */
  when?: string;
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

/** The condition for an attribute, in CEL. */
export const whenIs = (name: string, value: string) => {
  const isPlain = /^[A-Za-z_]\w*(\.[A-Za-z_]\w*)*$/.test(name) && !['attributes', 'message', 'target'].includes(name);
  return `${isPlain ? name : `attributes[${JSON.stringify(name)}]`} == ${JSON.stringify(value)}`;
};

export const LEVELS = ['off', 'error', 'warn', 'info', 'debug', 'trace'] as const;
export type Level = (typeof LEVELS)[number];

const parts = (text: string) => text.split(',').map((part) => part.trim()).filter(Boolean);

/** The level that all of a line as in `RUST_LOG` has, if there is one. */
export const levelOf = (text: string): Level | undefined => {
  const found = new Set(parts(text).map((part) => part.slice(part.lastIndexOf('=') + 1)));
  const [only] = found;
  return found.size === 1 ? LEVELS.find((level) => level === only) : undefined;
};

/** The same modules at another level, or all of them. */
export const withLevel = (text: string, level: Level) =>
  parts(text)
    .filter((part) => part.includes('='))
    .map((part) => `${part.slice(0, part.lastIndexOf('='))}=${level}`)
    .join(',') || level;

/** The level of a module, which the longest name that it starts with decides. */
const levelAt = (text: string, module: string) => {
  const levels = parts(text).map((part) => {
    const at = part.lastIndexOf('=');
    return { name: part.slice(0, Math.max(at, 0)), level: LEVELS.indexOf(part.slice(at + 1).toLowerCase() as Level) };
  });
  // The last one counts when a name is there twice.
  const fits = levels.filter(({ name }) => module.startsWith(name)).reverse();
  return fits.sort((a, b) => b.name.length - a.name.length)[0]?.level;
};

/** Whether some module would write less than usual. */
export const isLower = (asked: string, usual: string) => {
  // In between these names, no level changes.
  const names = ['', ...parts(`${asked},${usual}`).map((part) => part.slice(0, Math.max(part.lastIndexOf('='), 0)))];
  return names.some((name) => {
    const [to, from] = [levelAt(asked, name), levelAt(usual, name)];
    return to !== undefined && from !== undefined && to >= 0 && to < from;
  });
};

/** What a poll saw of an override while it was in force. */
export interface Seen {
  /** In milliseconds. */
  time: number;
  logs: number;
  spans: number;
}

/** Such as `about 12 per second`. Undefined until there is enough to go by. */
export const ratesOf = (seen: Seen[]) => {
  const [from, to] = [seen[0], seen[seen.length - 1]];
  // The instances only tell their counts every 5 seconds.
  if (!from || to.time - from.time < 10_000) {
    return undefined;
  }
  const rate = (count: number) => {
    const second = (1000 * count) / (to.time - from.time);
    const [value, per] = second < 1 ? [60 * second, 'minute'] : [second, 'second'];
    return count ? `about ${Math.round(value).toLocaleString('en')} per ${per}` : 'none';
  };
  return { logs: rate(to.logs - from.logs), spans: rate(to.spans - from.spans) };
};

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

/** Logs for what is only about logs, or both. */
export const levelsFor = (isLogs: boolean, level: string) => (isLogs ? { logs: level } : { logs: level, traces: level });

/** What a link to Hītari's page asks for, such as `?service=shop&logs=shop::prices=debug`. */
export const wantedOf = (search: string): Wanted | undefined => {
  const params = new URLSearchParams(search);
  const service = params.get('service');
  if (!service) {
    return undefined;
  }
  return {
    service,
    namespace: params.get('namespace') ?? undefined,
    cluster: params.get('cluster') ?? undefined,
    logs: params.get('logs') ?? undefined,
    traces: params.get('traces') ?? undefined,
    when: params.get('when') ?? undefined,
  };
};
