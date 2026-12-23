import assert from 'node:assert/strict';
import { test } from 'node:test';
import { attributesOf, moduleOf, serviceOf, serviceOfQueries, wantedOf } from './links.ts';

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
  assert.deepEqual(wantedOf('?service=shop&target=shop::prices&where=customer.id%3D42&where=q%3Da%3Db'), {
    service: 'shop', namespace: undefined, cluster: undefined, targets: ['shop::prices'], attributes: { 'customer.id': '42', q: 'a=b' },
  });
  assert.equal(wantedOf(''), undefined);
});
