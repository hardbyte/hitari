// Made-up services for `kubectl hitari ui --demo`. It behaves like the control service, with
// everything in memory.
{
  const minute = 60_000, user = 'ana', now = () => Date.now();
  const iso = ms => new Date(ms).toISOString();
  const LEVELS = ['off', 'error', 'warn', 'info', 'debug', 'trace'], PER_SECOND = { off: 0, error: 0, warn: 0, info: 0, debug: 9, trace: 40 };
  const UNITS = { s: 1000, m: minute, h: 60 * minute, d: 1440 * minute };
  const long = text => [...text.matchAll(/(\d+)\s*([smhd])/g)].reduce((sum, [, n, unit]) => sum + n * UNITS[unit], 0);
  const rules = more => ({ services: [], maxLevel: 'trace', except: [], duration: { default: '30m', max: '8h' }, maxActiveEach: 5,
    ...more });
  const service = (name, instances, usualLogs = 'info', usualTraces = usualLogs) => ({ name, instances, usualLogs, usualTraces });
  const spaces = {
    shop: {
      policies: [{ name: 'default', spec: rules(), services: [service('basket', 3), service('search', 6, 'info,search::index=warn'), service('shop', 4), service('stock', 2, 'info', '')] }],
      overrides: [],
    },
    payments: {
      policies: [{ name: 'default', services: [service('cards', 3), service('ledger', 2)],
        spec: rules({ maxLevel: 'debug', except: ['cards::vault'], duration: { default: '15m', max: '1h' } }) }],
      overrides: [],
    },
  };
  let made = 0;
  const add = (space, spec, status, ago = 0) => {
    const name = `${spec.service}-${(0x5a3c + 7919 * ++made).toString(36)}`;
    const change = { name, created: iso(now() - ago), spec: { policyRef: { name: 'default' }, ...spec }, status };
    spaces[space].overrides.push(change);
    return change;
  };
  const activate = (change, ago = 0) => {
    change.status = { phase: 'Active', message: 'tells the service', expiresAt: iso(now() - ago + long(change.spec.duration ?? '30m')) };
    change.since = now() - ago;
  };
  activate(add('shop', { service: 'shop', logs: 'shop::prices=debug', traces: 'shop::prices=debug', when: 'customer.id == "42"', duration: '20m', requestedBy: 'ana', reason: 'Customer 42 sees wrong prices' }, {}, 7 * minute), 7 * minute);
  activate(add('shop', { service: 'stock', logs: 'stock::query=trace', duration: '1h', requestedBy: 'oncall-agent', reason: 'Slow answers since the deploy' }, {}, 22 * minute), 22 * minute);
  activate(add('shop', { service: 'search', logs: 'search::index=error', when: '!has(customer.id) || region in ["eu", "uk"]', duration: '4h', requestedBy: 'ben', reason: 'Too noisy during the import' }, {}, 5 * minute), 5 * minute);
  add('shop', { service: 'basket', logs: 'debug', duration: '30m', requestedBy: 'ben' },
    { phase: 'Ended', message: 'its time is over', endedAt: iso(now() - 50 * minute), logsAdded: 18240, instances: 3, confirmed: 3 }, 80 * minute);
  add('shop', { service: 'serach', logs: 'debug', traces: 'debug', duration: '30m', requestedBy: 'ana', reason: 'Empty results for "tyre"' },
    { phase: 'Ended', message: 'its time is over', endedAt: iso(now() - 95 * minute), logsAdded: 0, instances: 0, confirmed: 0 }, 125 * minute);
  activate(add('payments', { service: 'ledger', traces: 'ledger::totals=debug', duration: '15m', requestedBy: 'ben', reason: 'Totals differ by one cent' }, {}, 3 * minute), 3 * minute);

  const parts = levels => (levels ?? '').split(',').filter(Boolean).map(part => ({ target: part.split('=').at(-2) ?? '', level: part.split('=').at(-1) }));
  const step = space => {
    const { policies, overrides } = spaces[space];
    for (const change of overrides) {
      const { spec, status } = change;
      if (status.phase !== 'Active') continue;
      if (now() >= Date.parse(status.expiresAt)) {
        Object.assign(status, { phase: 'Ended', message: 'its time is over', endedAt: status.expiresAt });
        continue;
      }
      const age = now() - change.since;
      const running = policies[0].services.find(({ name }) => name === spec.service);
      if (age < 1000) continue;
      if (!running) {
        const others = policies[0].services.map(({ name }) => name).join(', ');
        Object.assign(status, { instances: 0, confirmed: 0, message: `no instance of ${spec.service} asks for levels in this namespace, only ${others}` });
        continue;
      }
      // Each instance asks every 5 seconds.
      const confirmed = Math.min(running.instances, Math.floor(age / 5000 * running.instances));
      const seconds = Math.max(0, age - 5000) / 1000 * running.instances * (spec.when ? 0.1 : 1);
      const counts = (levels, usual, slower) => {
        const asked = usual ? parts(levels) : [];
        const each = seconds * (levels?.includes('=') ? 0.3 : 1) / slower;
        // The usual comes at a steady rate, and only a lower level holds it back.
        const isLower = asked.length && asked.every(({ level }) => LEVELS.indexOf(level) < LEVELS.indexOf('info'));
        return [Math.floor(each * Math.max(0, ...asked.map(({ level }) => PER_SECOND[level]))), isLower ? Math.floor(each * 3) : 0];
      };
      const [logsAdded, logsRemoved] = counts(spec.logs, running.usualLogs, 1), [spansAdded, spansRemoved] = counts(spec.traces, running.usualTraces, 4);
      const cannot = spec.traces && !running.usualTraces ? ', but this service has no traces that Hītari can change' : '';
      const refused = cannot && !spec.logs ? confirmed : 0;
      Object.assign(status, { instances: running.instances, confirmed: confirmed - refused, refused, logsAdded, logsRemoved, spansAdded, spansRemoved,
        message: `in force on ${confirmed - refused} of ${running.instances} instances${confirmed ? cannot : ''}` });
    }
  };
  const find = (space, name) => {
    const change = spaces[space].overrides.find(change => change.name === name);
    if (!change) throw new Error(`telemetryoverrides.hitari.dev "${name}" not found`);
    return change;
  };
  self.hitariDemo = {
    me: async () => ({ user, context: 'demo', cluster: ['--context', 'demo'], namespace: 'shop', namespaces: Object.keys(spaces), note: 'A demo with made-up services. You are ana.' }),
    state: async space => {
      step(space);
      return structuredClone(spaces[space]);
    },
    set: async (space, spec) => {
      const change = add(space, spec, {});
      const { except, maxLevel } = spaces[space].policies[0].spec;
      if ([spec.logs, spec.traces].flatMap(parts).some(({ target, level }) => LEVELS.indexOf(level) > LEVELS.indexOf(maxLevel) || except.some(start => target.startsWith(start)))) {
        change.status = { phase: 'Denied', message: 'the policy does not allow it', endedAt: iso(now()) };
      } else activate(change);
      return { name: change.name };
    },
    // Only the real one can read CEL.
    check: async () => ({}),
    end: async (space, name) => {
      const change = find(space, name);
      change.spec.endedBy = 'ana';
      Object.assign(change.status, { phase: 'Ended', message: 'ended early by ana', endedAt: iso(now()) });
    },
  };
}
