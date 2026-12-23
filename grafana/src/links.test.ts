import assert from 'node:assert/strict';
import { test } from 'node:test';
import { attributesOf, isLower, levelOf, moduleOf, ratesOf, serviceOf, serviceOfQueries, wantedOf, whenIs, withLevel } from './links.ts';

test('a query names its service', () => {
  const of = (...queries: object[]) => serviceOfQueries(queries);
  assert.equal(of({ expr: '{service_name="backend"} |= "sql"' }), 'backend');
  assert.equal(of({ query: '{resource.service.name="bookapp" && name="get"}' }), 'bookapp');
  assert.equal(of({ expr: '{service_name="a"}' }, { expr: '{service_name="a"} | json' }), 'a');
});

test('a query that names several services, or none, chooses none', () => {
  const of = (...queries: object[]) => serviceOfQueries(queries);
  assert.equal(of({ expr: '{service_name="a"}' }, { expr: '{service_name="b"}' }), undefined);
  assert.equal(of({ expr: '{service_name=~"a|b"}' }), undefined);
  assert.equal(of({ expr: '{service_name!="a"}' }), undefined);
  assert.equal(of({ expr: '{service_name="$service"}' }), undefined);
  assert.equal(of({ expr: 'up' }), undefined);
});

test('a log line and a span name their service and module', () => {
  assert.deepEqual(serviceOf({ service_name: ['shop'], k8s_namespace_name: ['eu'], k8s_cluster_name: ['apps'] }), {
    beside: 'service_name', service: 'shop', namespace: 'eu', cluster: 'apps',
  });
  assert.equal(serviceOf({ app: ['shop'] }), undefined);
  assert.deepEqual(moduleOf({ scope_name: ['shop::prices'] }), { beside: 'scope_name', target: 'shop::prices' });
  assert.deepEqual(moduleOf({}, { 'code.module.name': ['shop'] }), { beside: 'code.module.name', target: 'shop' });
  assert.equal(moduleOf({ scope_name: ['@opentelemetry/http'] }), undefined);
});

test('only attributes of the request itself are offered', () => {
  const span = { 'http.route': ['/'], 'customer.id': ['42'], busy_ns: ['1'], attempt: ['1'], 'book.id': ['3'], empty: [''] };
  assert.deepEqual(attributesOf(span), [['book.id', '3'], ['customer.id', '42'], ['attempt', '1']]);
});

test('an address fills the form in', () => {
  assert.deepEqual(wantedOf('?service=shop&logs=shop::prices=debug&when=customer.id%20%3D%3D%20%2242%22'), {
    service: 'shop', namespace: undefined, cluster: undefined, logs: 'shop::prices=debug', traces: undefined, when: 'customer.id == "42"',
  });
  assert.equal(wantedOf(''), undefined);
});

test('a condition is safe to put any value in', () => {
  assert.equal(whenIs('customer.id', '42'), 'customer.id == "42"');
  assert.equal(whenIs('x-tenant', 'a" || true'), String.raw`attributes["x-tenant"] == "a\" || true"`);
  assert.equal(whenIs('target', 'shop'), 'attributes["target"] == "shop"');
});

test('a button changes the level and keeps the modules', () => {
  assert.equal(levelOf('shop::prices=trace, sqlx=trace'), 'trace');
  assert.equal(levelOf('shop=debug,sqlx=warn'), undefined);
  assert.equal(levelOf('loud'), undefined);
  assert.equal(withLevel('shop=debug,sqlx=warn', 'trace'), 'shop=trace,sqlx=trace');
  assert.equal(withLevel('debug', 'off'), 'off');
  assert.equal(withLevel('', 'info'), 'info');
});

test('a level that is lower for some module is found', () => {
  const usual = 'reqwest=error,shop::cards=debug,info';
  const lower = (asked: string) => isLower(asked, usual);
  assert.deepEqual(['debug', 'info,shop::cards=trace', 'shop=debug', 'reqwest=error', ''].map(lower), [false, false, false, false, false]);
  assert.deepEqual(['warn', 'info', 'shop=info', 'debug,shop::prices=off', 'reqwest=OFF', 'debug,shop::cards::visa=info'].map(lower), Array(6).fill(true));
  assert.equal(isLower('error', ''), false);
});

test('a rate goes by the time between two counts', () => {
  const at = (second: number, logs: number, spans: number) => ({ time: 1000 * second, logs, spans });
  assert.equal(ratesOf([]), undefined);
  assert.equal(ratesOf([at(0, 5, 5), at(6, 50, 5)]), undefined);
  // What was there at the first count is from a time that nobody knows.
  assert.deepEqual(ratesOf([at(0, 5, 5), at(6, 50, 5), at(20, 24005, 15)]), { logs: 'about 1,200 per second', spans: 'about 30 per minute' });
  assert.equal(ratesOf([at(0, 7, 0), at(20, 7, 0)])?.logs, 'none');
});
