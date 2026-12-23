import { test } from 'node:test';
import { deepEqual, equal, throws } from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { itemsOf, judgeOf, resultOf, type Line, type Trace } from './preview.ts';

const wasm = '../preview/target/wasm32-unknown-unknown/release/hitari_preview.wasm';
const judge = await judgeOf(readFileSync(new URL(wasm, import.meta.url)));

const text = (values: Record<string, string>) =>
  Object.entries(values).map(([key, stringValue]) => ({ key, value: { stringValue } }));
const span = (id: string, parent: string | undefined, target: string, attributes: Record<string, string>, kind = 'SPAN_KIND_INTERNAL') => ({
  spanId: btoa(id), parentSpanId: parent && btoa(parent), name: id, kind,
  startTimeUnixNano: '1000000000', attributes: text({ target, ...attributes }),
});
const batch = (service: string, ...spans: Array<ReturnType<typeof span>>) => ({
  resource: { attributes: text({ 'service.name': service }) }, scopeSpans: [{ spans }],
});
const hex = (id: string) => Buffer.from(id).toString('hex');
const line = (message: string, labels: Record<string, string>): Line => ({
  time: '2000000000', text: message, labels: { service_name: 'shop', scope_name: 'shop::prices', level: 'INFO', ...labels },
});

const trace: Trace = {
  batches: [
    batch('web', span('web', undefined, 'web', { region: 'eu' })),
    batch('shop',
      span('request', 'web', 'shop', { 'customer.id': '42' }, 'SPAN_KIND_SERVER'),
      span('price', 'request', 'shop::prices', { sku: '7' }),
      span('query', 'price', 'sqlx', {})),
  ],
};
const lines = [
  line('priced', { trace_id: 't1', span_id: hex('price'), order_total: '700' }),
  line('sampled out', { trace_id: 't2', span_id: hex('gone') }),
  line('started', {}),
  line('not looked at', { trace_id: 't3' }),
];
const items = itemsOf('shop', lines, new Map([['t1', trace], ['t2', undefined]]));
const look = (kind: 'logs' | 'traces', levels: string, when: string) => {
  const { all, counts, examples, missing } = resultOf(judge, items[kind], levels, when);
  const some: Partial<typeof counts> = Object.fromEntries(Object.entries(counts).filter(([, count]) => count));
  return { all, ...some, examples: examples.map(({ title }) => title), missing };
};

test('a record is judged with the spans around it', () => {
  deepEqual(look('logs', 'debug', 'customer.id == "42"'), { all: 3, holds: 1, unknown: 1, fails: 1, examples: ['priced'], missing: {} });
  deepEqual(look('logs', 'debug', 'message.startsWith("start")'), { all: 3, holds: 1, fails: 2, examples: ['started'], missing: {} });
});

test('a span is judged by those around it, and not by its own attributes', () => {
  deepEqual(look('traces', 'debug', 'customer.id == 42'), { all: 3, holds: 2, inside: 1, examples: ['price', 'query'], missing: {} });
  deepEqual(look('traces', 'debug', 'sku == "7"').examples, ['query']);
  // Only its own attribute speaks against this one, which the service can't know in time.
  equal(look('traces', 'shop::prices=debug', '!has(attributes.sku)').fails, 1);
  deepEqual(look('traces', 'shop=debug', ''), { all: 3, holds: 2, other: 1, examples: ['request', 'price'], missing: {} });
});

test('what another service has is not known', () => {
  deepEqual(look('traces', 'debug', 'region == "eu"'), { all: 3, unknown: 3, examples: [], missing: { region: null } });
});

test('an attribute that nothing stored has makes the result unknown, and not zero', () => {
  equal(look('logs', 'debug', 'tenant == "a"').unknown, 3);
  equal(look('logs', 'debug', '!has(attributes.tenant)').unknown, 3);
  // The other side decides here.
  equal(look('logs', 'debug', 'tenant == "a" || message == "started"').holds, 1);
  equal(look('logs', 'debug', 'tenant == "a" && message == "started"').fails, 2);
});

test('the names that Loki changes are found', () => {
  deepEqual(look('logs', 'debug', 'order.total > 500').examples, ['priced']);
  deepEqual(look('logs', 'debug', 'customer_id == "42"').missing, { customer_id: 'customer.id' });
});

test('a lower level holds back what is more detailed', () => {
  equal(look('logs', 'warn', '').heldBack, 3);
  equal(look('logs', 'info', '').holds, 3);
  equal(look('traces', 'off', 'customer.id == "42"').heldBack, 2);
});

test('it says what is wrong', () => {
  throws(() => look('logs', 'debug', 'tenant == '), /something is missing at the end/);
  throws(() => look('logs', 'loud', ''), /there is no level loud/);
  equal(look('logs', 'debug', `${'('.repeat(12)}message == "started"${')'.repeat(12)}`).holds, 1);
  throws(() => look('logs', 'debug', `${'('.repeat(500)}a${')'.repeat(500)}`));
  equal(look('logs', 'debug', 'message == "started"').holds, 1);
});
